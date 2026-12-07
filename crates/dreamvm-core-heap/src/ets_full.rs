//! Complete 4-mode `SPACE_DETACHED` (`0b11`) ETS engine (`Set`, `OrderedSet`, `Bag`,
//! `DuplicateBag`) backed by `OriginAlloc<Ets>`, supporting `TAG_OVERFLOW` mid-BIF inputs,
//! iterative structural value hashing, atomic `update_element` and
//! `update_counter` with `i61 <-> BigInt` promotion/demotion, key-bound `OrderedSet`
//! continuations, and select scans with [`crate::match_spec`]'s compiled specs.

use crate::match_spec::{CompiledMatchSpec, Host, ScanState};
use core::cmp::Ordering;
use core::hint::cold_path;
use core::sync::atomic::{AtomicI64, AtomicU32, AtomicUsize, Ordering as AtomicOrdering};
use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock, RwLock, TryLockError};

use dreamvm_core_word::{
    AtomTable, FunIdentityTable, HDR_BIG_INT, HDR_CLOSURE, HDR_COLD_HANDLE, HDR_EXTERNAL_ID,
    HDR_FLATMAP, HDR_FLOAT, HDR_HAMT_NODE, HDR_HEAP_BIN, HDR_LOCAL_REF, HDR_NATIVE_REC,
    HDR_REFC_BIN, HDR_SUB_BIN, HDR_SUBTAG_MASK, HDR_TUPLE, RawWord, SMALL_MAX, SMALL_MIN,
    SPACE_DETACHED, SPACE_LITERAL, SPACE_YOUNG, TAG_BOXED, TAG_CONS, TAG_MASK, TAG_OVERFLOW,
    TAG_TUPLE,
};

use crate::bigint::OwnedBigInt;
use crate::cold_resources::{ColdRef, cold_handle_key};
use crate::compare::{
    FunKey, beam_cmp_cross, beam_eq_exact_cross, collect_map_pairs, extract_bitstring,
};
use crate::origin_alloc::{Ets, OriginAlloc};
use crate::region::{
    HeaderLayout, HeapErr, HeapMut, RegionOwner, TrackedBinBox, TurnRead, alloc_tracked_bin_box,
    decode_header_layout, for_each_cold_carrier, pack_bytes_le_into_slice,
};

pub const ETS_SHARDS: usize = 16;
pub const ETS_SHARD_MASK: usize = ETS_SHARDS - 1;
pub const ETS_COUNTER_STRIPES: usize = 64;

/// `128 B`-aligned `RwLock` wrapper (`repr(align(128))`) for adjacent hash stripes and
/// CATree base nodes. The type guarantees only the alignment; whether that prevents
/// cross-core false sharing on a given part is a hardware observation.
#[repr(align(128))]
pub struct CacheAlignedRwLock<T>(pub RwLock<T>);

impl<T> core::ops::Deref for CacheAlignedRwLock<T> {
    type Target = RwLock<T>;

    #[inline(always)]
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

/// `128 B`-padded decentralized item and word delta stripe (`NLOCKS_WITH_ITEM_COUNTERS = 64`).
#[repr(align(128))]
struct CounterStripe {
    item_delta: AtomicI64,
    word_delta: AtomicI64,
}

impl CounterStripe {
    const fn new() -> Self {
        Self {
            item_delta: AtomicI64::new(0),
            word_delta: AtomicI64::new(0),
        }
    }
}

static NEXT_ETS_COUNTER_STRIPE: AtomicUsize = AtomicUsize::new(0);

thread_local! {
    static TLS_ETS_STRIPE_AND_RNG: core::cell::Cell<(usize, u32)> = const {
        core::cell::Cell::new((usize::MAX, 0x9E37_79B9))
    };
}

#[inline(always)]
fn tls_ets_stripe() -> usize {
    TLS_ETS_STRIPE_AND_RNG.with(|cell| {
        let (s, rng) = cell.get();
        if s != usize::MAX {
            s
        } else {
            let assigned = NEXT_ETS_COUNTER_STRIPE.fetch_add(1, AtomicOrdering::Relaxed)
                & (ETS_COUNTER_STRIPES - 1);
            cell.set((
                assigned,
                rng ^ (assigned as u32).wrapping_mul(0x85EB_CA6B) | 1,
            ));
            assigned
        }
    })
}

#[inline(always)]
fn tls_catree_next_rand() -> u32 {
    TLS_ETS_STRIPE_AND_RNG.with(|cell| {
        let (s, mut x) = cell.get();
        if x == 0 {
            x = 0x9E37_79B9;
        }
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        cell.set((s, x));
        x
    })
}

/// Write-concurrency lock policy passed to [`EtsTable::with_options`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum EtsWriteConcurrency {
    Off,
    On,
    Auto,
    ExplicitLocks(u32),
}

/// Concurrency and counter configuration for [`EtsTable::with_options`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EtsTableOptions {
    pub private: bool,
    pub read_concurrency: bool,
    pub write_concurrency: EtsWriteConcurrency,
    pub decentralized_counters: bool,
    pub debug_random_split_join: bool,
}

impl Default for EtsTableOptions {
    fn default() -> Self {
        Self {
            private: false,
            read_concurrency: false,
            write_concurrency: EtsWriteConcurrency::Off,
            decentralized_counters: false,
            debug_random_split_join: false,
        }
    }
}

pub type EtsWordVec = Vec<RawWord, OriginAlloc<Ets>>;
pub type EtsBinVec = Vec<Arc<TrackedBinBox>, OriginAlloc<Ets>>;
/// Cold-handle custody a detached row keeps for the handles it contains.
pub type EtsColdVec = Vec<ColdRef, OriginAlloc<Ets>>;

/// OTP ETS table mode (`set`, `ordered_set`, `bag`, `duplicate_bag`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum EtsTableType {
    Set,
    OrderedSet,
    Bag,
    DuplicateBag,
}

/// Appends `{Id, Size, Refc}` for each off-heap reference-counted binary reference
/// held by `row` (both direct `HDR_REFC_BIN` words and `HDR_SUB_BIN` slices backed
/// by an off-heap `HDR_REFC_BIN`).
///
/// `Id` is the backing `Arc`'s allocation address (process-local identity, not a
/// stable cross-process identifier). The walk visits at most `1 << 20` term nodes
/// per row and stops silently at that bound, so a deeply shared row can report a
/// truncated, per-visit (not per-distinct-binary) list.
fn row_binary_refs(row: &DetachedRow, out: &mut Vec<(u64, usize, usize)>) {
    if row.shared_bins.is_empty() {
        return;
    }
    // Bounds the walk of a term whose sharing makes its unshared form large.
    const MAX_VISITS: usize = 1 << 20;
    let words = &row.words[..];
    let detached = |w: RawWord| {
        matches!(w.0 & TAG_MASK, TAG_CONS | TAG_TUPLE | TAG_BOXED)
            && w.ptr_space() == SPACE_DETACHED
    };
    let refc_entry = |at: usize| {
        let hdr = words.get(at)?;
        if (hdr.0 & HDR_SUBTAG_MASK) != HDR_REFC_BIN {
            return None;
        }
        let bin = row.shared_bins.get(words.get(at + 1)?.0 as usize)?;
        let id = (Arc::as_ptr(bin) as *const u8 as usize) as u64;
        Some((id, bin.len(), Arc::strong_count(bin)))
    };
    let mut stack = vec![row.root];
    let mut visits = 0usize;
    while let Some(w) = stack.pop() {
        visits += 1;
        if visits > MAX_VISITS {
            break;
        }
        if !detached(w) {
            continue;
        }
        let at = w.ptr_index();
        if (w.0 & TAG_MASK) == TAG_CONS {
            if let Some(cell) = words.get(at..at + 2) {
                stack.push(cell[1]);
                stack.push(cell[0]);
            }
            continue;
        }
        let Some(&hdr) = words.get(at) else {
            continue;
        };
        match hdr.0 & HDR_SUBTAG_MASK {
            HDR_REFC_BIN => out.extend(refc_entry(at)),
            // `[Header, Original, ByteOffset, ByteSize]`.
            HDR_SUB_BIN => {
                if let Some(&orig) = words.get(at + 1)
                    && detached(orig)
                {
                    out.extend(refc_entry(orig.ptr_index()));
                }
            }
            _ => {
                if let Some(layout) = decode_layout_ext(hdr.0) {
                    for off in (layout.traced_start..layout.traced_end).rev() {
                        if let Some(&child) = words.get(at + off) {
                            stack.push(child);
                        }
                    }
                }
            }
        }
    }
}

/// RAII guard charging retained `DetachedRow::shared_bins` byte payloads to the
/// owning isolate's `IsolateQuotaAccount::ets_bin_retained` counter (`0` cost on host VMs).
struct EtsBinQuotaGuard(Option<(std::sync::Weak<crate::quota::IsolateQuotaAccount>, usize)>);

impl EtsBinQuotaGuard {
    #[inline(always)]
    const fn empty() -> Self {
        Self(None)
    }

    #[inline]
    fn for_bins(shared_bins: &EtsBinVec) -> Self {
        if shared_bins.is_empty() || !crate::quota::has_active_isolate_quota() {
            return Self(None);
        }
        let bytes = shared_bins
            .iter()
            .fold(0usize, |acc, b| acc.saturating_add(b.len()));
        if bytes == 0 {
            return Self(None);
        }
        let weak = crate::quota::with_current_isolate_quota(|acct| {
            acct.record_ets_bin_retain(bytes);
            Arc::downgrade(acct)
        });
        Self(weak.map(|w| (w, bytes)))
    }
}

impl Clone for EtsBinQuotaGuard {
    fn clone(&self) -> Self {
        if let Some((ref weak, bytes)) = self.0
            && let Some(acct) = weak.upgrade()
        {
            acct.record_ets_bin_retain(bytes);
            return Self(Some((weak.clone(), bytes)));
        }
        Self(None)
    }
}

impl Drop for EtsBinQuotaGuard {
    fn drop(&mut self) {
        if let Some((weak, bytes)) = self.0.take()
            && let Some(acct) = weak.upgrade()
        {
            acct.record_ets_bin_release(bytes);
        }
    }
}

thread_local! {
    /// Resource custody of rows retired while a [`DeferredRetirement`] is live on
    /// this thread, held until the outermost one ends.
    static DEFERRED_RETIREMENT: core::cell::RefCell<(usize, Vec<ColdRef>)> =
        const { core::cell::RefCell::new((0, Vec::new())) };
}

/// Postpones the destructors of resources held by rows retired on this thread
/// until the guard is dropped.
///
/// A resource destructor may call back into the table (`len`, `info`). Running
/// it while the caller still holds the table's mutation guard could wait behind
/// a queued exclusive operation that waits on that guard. Declare this guard so
/// it drops after the table guard: the table guard is released first, then the
/// postponed destructors run. Guards nest; only the outermost one releases.
#[must_use = "retired resources are only postponed while the guard is held"]
pub struct DeferredRetirement(());

impl DeferredRetirement {
    pub fn begin() -> Self {
        DEFERRED_RETIREMENT.with(|d| d.borrow_mut().0 += 1);
        Self(())
    }
}

impl Drop for DeferredRetirement {
    fn drop(&mut self) {
        let retired = DEFERRED_RETIREMENT.with(|d| {
            let mut d = d.borrow_mut();
            d.0 -= 1;
            if d.0 == 0 {
                core::mem::take(&mut d.1)
            } else {
                Vec::new()
            }
        });
        // Destructors run outside the borrow so they may retire rows themselves.
        drop(retired);
    }
}

impl Drop for DetachedRow {
    #[inline]
    fn drop(&mut self) {
        if self.cold_refs.is_empty() {
            return;
        }
        DEFERRED_RETIREMENT.with(|d| {
            let mut d = d.borrow_mut();
            if d.0 > 0 {
                while let Some(cold) = self.cold_refs.pop() {
                    d.1.push(cold);
                }
            }
        });
    }
}

/// Self-contained compact `SPACE_DETACHED` (`0b11`) row slab accounted under `OriginAlloc<Ets>`.
///
/// Treat a row as immutable once admitted: `ets_bin_guard` charged the retained
/// bin bytes captured by `from_parts`, so mutating `shared_bins` (or swapping in a
/// new row other than through the crate's replace-and-retire helpers) afterwards
/// desynchronizes that charge from the row's contents.
pub struct DetachedRow {
    pub words: EtsWordVec,
    pub shared_bins: EtsBinVec,
    /// One carrier per distinct cold handle in `words`, so a stored resource stays alive.
    pub cold_refs: EtsColdVec,
    pub root: RawWord,
    ets_bin_guard: EtsBinQuotaGuard,
}

impl Clone for DetachedRow {
    fn clone(&self) -> Self {
        let mut words: EtsWordVec = Vec::with_capacity_in(self.words.len(), OriginAlloc::new());
        words.extend_from_slice(&self.words);
        let mut shared_bins: EtsBinVec =
            Vec::with_capacity_in(self.shared_bins.len(), OriginAlloc::new());
        for b in &self.shared_bins {
            shared_bins.push(Arc::clone(b));
        }
        let mut cold_refs: EtsColdVec =
            Vec::with_capacity_in(self.cold_refs.len(), OriginAlloc::new());
        cold_refs.extend(self.cold_refs.iter().cloned());
        Self {
            words,
            shared_bins,
            cold_refs,
            root: self.root,
            ets_bin_guard: self.ets_bin_guard.clone(),
        }
    }
}

#[inline(always)]
fn decode_layout_ext(hdr: u64) -> Option<HeaderLayout> {
    if (hdr & HDR_SUBTAG_MASK) == HDR_COLD_HANDLE {
        return Some(HeaderLayout {
            total_words: 2,
            traced_start: 0,
            traced_end: 0,
            marks_refc_bin: false,
        });
    }
    decode_header_layout(hdr)
}

/// Adds a clone of `cold` to `carriers` unless they already hold that custody.
fn push_cold_carrier(carriers: &mut EtsColdVec, cold: &ColdRef) {
    if !carriers.iter().any(|c| c.same_custody(cold)) {
        carriers.push(cold.clone());
    }
}

pub(crate) fn row_cold_carriers(
    row: &DetachedRow,
    slot_idx: u32,
    generation: u32,
) -> impl Iterator<Item = &ColdRef> {
    row.cold_refs.iter().filter(move |c| {
        let id = c.id();
        id.slot_idx == slot_idx && id.generation == generation
    })
}

#[inline(always)]
const fn is_immediate_word(w: RawWord) -> bool {
    !w.is_direct_ptr() && (w.0 & TAG_MASK) != TAG_OVERFLOW
}

impl DetachedRow {
    /// Constructs a `DetachedRow` from pre-built components, recording retained off-heap
    /// binary bytes on the active isolate's quota account when applicable.
    #[inline]
    #[must_use]
    pub fn from_parts(
        words: EtsWordVec,
        shared_bins: EtsBinVec,
        cold_refs: EtsColdVec,
        root: RawWord,
    ) -> Self {
        let ets_bin_guard = EtsBinQuotaGuard::for_bins(&shared_bins);
        Self {
            words,
            shared_bins,
            cold_refs,
            root,
            ets_bin_guard,
        }
    }

    /// Builds a compact `DetachedRow` for a tuple whose elements are all immediates
    /// (`0` `HashMap`, `0` worklist `Vec`, `1` exact-size `EtsWordVec`).
    #[inline]
    fn from_flat_immediate_tuple(obj: &[RawWord], target_space: usize) -> Self {
        let mut words: EtsWordVec = Vec::with_capacity_in(obj.len(), OriginAlloc::new());
        words.extend_from_slice(obj);
        Self {
            words,
            shared_bins: Vec::new_in(OriginAlloc::new()),
            cold_refs: Vec::new_in(OriginAlloc::new()),
            root: RawWord::direct(TAG_TUPLE, target_space, 0),
            ets_bin_guard: EtsBinQuotaGuard::empty(),
        }
    }

    /// Reuses the word buffer for a flat immediate tuple when possible.
    /// A row with external backing is returned for disposal outside the writer.
    #[inline]
    fn overwrite_with_flat_immediate_tuple(&mut self, obj: &[RawWord]) -> Option<Self> {
        if !self.shared_bins.is_empty() || !self.cold_refs.is_empty() {
            let row = Self::from_flat_immediate_tuple(obj, SPACE_DETACHED);
            return Some(core::mem::replace(self, row));
        }
        self.words.clear();
        self.words.extend_from_slice(obj);
        if self.words.capacity() > obj.len().saturating_mul(4).max(32) {
            self.words.shrink_to_fit();
        }
        self.root = RawWord::direct(TAG_TUPLE, SPACE_DETACHED, 0);
        None
    }

    /// Extracts a self-contained key-only `SPACE_DETACHED` pivot for `CatreeRouteNode`
    /// with **zero `ColdRef`s** and **zero `Arc<TrackedBinBox>` handles** (inlining any
    /// `HDR_REFC_BIN` key bytes into `OriginAlloc<Ets>` `HDR_HEAP_BIN` words).
    ///
    /// A refc key whose backing lookup fails inlines as the empty byte string; every
    /// other shape assumption fails fast, so callers must pass keys from a valid row.
    /// The inlined bytes are charged as row words, not as retained bin bytes.
    fn extract_key_only_pivot(&self, key_word: RawWord) -> (Self, RawWord) {
        if !key_word.is_direct_ptr() || key_word.ptr_space() != SPACE_DETACHED {
            return (
                Self {
                    words: Vec::new_in(OriginAlloc::new()),
                    shared_bins: Vec::new_in(OriginAlloc::new()),
                    cold_refs: Vec::new_in(OriginAlloc::new()),
                    root: key_word,
                    ets_bin_guard: EtsBinQuotaGuard::empty(),
                },
                key_word,
            );
        }
        let mut words: EtsWordVec = Vec::with_capacity_in(8, OriginAlloc::new());
        let mut root_slot = key_word;
        let mut memo: HashMap<u64, RawWord> = HashMap::new();
        let mut stack: Vec<(usize, bool, RawWord)> = vec![(0, true, key_word)];

        while let Some((dst_slot_idx, is_root, src_word)) = stack.pop() {
            let resolved = if !src_word.is_direct_ptr() || src_word.ptr_space() != SPACE_DETACHED {
                src_word
            } else if let Some(&cached) = memo.get(&src_word.0) {
                cached
            } else {
                let ptr_tag = src_word.0 & TAG_MASK;
                if ptr_tag == TAG_CONS {
                    let pair = self
                        .object_tail(src_word, TAG_CONS)
                        .and_then(|s| s.get(..2))
                        .expect("valid detached cons in key");
                    let dst_idx = words.len();
                    words.push(pair[0]);
                    words.push(pair[1]);
                    let out = RawWord::direct(TAG_CONS, SPACE_DETACHED, dst_idx);
                    memo.insert(src_word.0, out);
                    stack.push((dst_idx + 1, false, pair[1]));
                    stack.push((dst_idx, false, pair[0]));
                    out
                } else {
                    let tail = self
                        .object_tail(src_word, ptr_tag)
                        .expect("valid detached object in key");
                    let hdr = tail[0];
                    let layout = decode_layout_ext(hdr.0).expect("valid detached header in key");
                    if layout.marks_refc_bin {
                        let byte_len = RawWord::header_payload(hdr.0);
                        let src_bin_id = tail.get(1).map_or(0, |w| w.0 as u32);
                        let bytes = self
                            .refc_slice(src_word, src_bin_id, byte_len)
                            .unwrap_or(&[]);
                        let data_words = bytes.len().div_ceil(8);
                        let dst_idx = words.len();
                        words.push(RawWord::heap_bin_header(bytes.len()));
                        words.resize(dst_idx + 1 + data_words, RawWord(0));
                        pack_bytes_le_into_slice(
                            &mut words[dst_idx + 1..dst_idx + 1 + data_words],
                            bytes,
                        );
                        let out = RawWord::direct(TAG_BOXED, SPACE_DETACHED, dst_idx);
                        memo.insert(src_word.0, out);
                        out
                    } else {
                        let obj = &tail[..layout.total_words];
                        let dst_idx = words.len();
                        words.extend_from_slice(obj);
                        let out = RawWord::direct(ptr_tag, SPACE_DETACHED, dst_idx);
                        memo.insert(src_word.0, out);
                        for off in (layout.traced_start..layout.traced_end).rev() {
                            stack.push((dst_idx + off, false, obj[off]));
                        }
                        out
                    }
                }
            };
            if is_root {
                root_slot = resolved;
            } else {
                words[dst_slot_idx] = resolved;
            }
        }
        words.shrink_to_fit();
        (
            Self {
                words,
                shared_bins: Vec::new_in(OriginAlloc::new()),
                cold_refs: Vec::new_in(OriginAlloc::new()),
                root: root_slot,
                ets_bin_guard: EtsBinQuotaGuard::empty(),
            },
            root_slot,
        )
    }

    /// Extracts a 1-based element `RawWord` directly from the detached root tuple in `O(1)`.
    #[inline(always)]
    pub fn root_tuple_element_1based(&self, pos_1based: usize) -> Option<RawWord> {
        if pos_1based == 0 || (self.root.0 & TAG_MASK) != TAG_TUPLE {
            return None;
        }
        let idx = self.root.ptr_index();
        let tail = self.words.get(idx..)?;
        let hdr = tail.first()?.0;
        if (hdr & HDR_SUBTAG_MASK) != HDR_TUPLE {
            return None;
        }
        let arity = RawWord::header_payload(hdr);
        if pos_1based > arity {
            return None;
        }
        tail.get(pos_1based).copied()
    }

    /// Returns the arity of the detached root tuple.
    #[inline(always)]
    pub fn root_tuple_arity(&self) -> Option<usize> {
        if (self.root.0 & TAG_MASK) != TAG_TUPLE {
            return None;
        }
        let idx = self.root.ptr_index();
        let hdr = self.words.get(idx)?.0;
        if (hdr & HDR_SUBTAG_MASK) != HDR_TUPLE {
            return None;
        }
        Some(RawWord::header_payload(hdr))
    }

    /// Copies an arbitrary term DAG (supporting `TAG_OVERFLOW`) from `HeapMut` into a
    /// self-contained `SPACE_DETACHED` `DetachedRow`.
    pub fn from_heap_mut(heap: &mut HeapMut<'_>, root: RawWord) -> Result<Self, HeapErr> {
        build_detached_from_source(HeapMutCopySrc(heap), root, SPACE_DETACHED)
    }

    /// Copies an arbitrary term DAG from `RegionOwner` into a `SPACE_DETACHED` `DetachedRow`.
    ///
    /// A `with_heap_mut` closure that cannot open (unavailable old-space extent)
    /// is reported as the `HeapErr::BadArg` sentinel.
    pub fn from_owner(owner: &mut RegionOwner, root: RawWord) -> Result<Self, HeapErr> {
        let mut res = Err(HeapErr::BadArg);
        let _ = owner.with_heap_mut(|heap| {
            res = Self::from_heap_mut(heap, root);
        });
        res
    }

    /// Copies `word` (which may be `self.root` or any sub-DAG inside `self`) into `heap`
    /// (`SPACE_YOUNG` / `OverflowScratch`), sharing `Arc<TrackedBinBox>` binaries zero-copy.
    ///
    /// Source words that cannot be classified or whose backing lookup fails pass
    /// through unchanged rather than erroring; valid row storage (and, for kept
    /// literals, literal-space leaves) is therefore a caller-side guarantee.
    pub fn copy_to_heap(&self, heap: &mut HeapMut<'_>, word: RawWord) -> RawWord {
        copy_term_source_to_heap(self, word, heap)
    }
}

// ============================================================================
// Iterative DAG Copy (`HeapMut`/`TermSource` -> `DetachedRow` -> `HeapMut`)
// ============================================================================

struct HeapMutCopySrc<'a, 'b>(&'a mut HeapMut<'b>);

fn copy_read_tail(heap: &HeapMut<'_>, word: RawWord, ptr_tag: u64) -> Option<Vec<RawWord>> {
    if ptr_tag == TAG_CONS {
        let pair = heap.object_tail(word, TAG_CONS)?.get(..2)?;
        return Some(vec![pair[0], pair[1]]);
    }
    let tail = heap.object_tail(word, ptr_tag)?;
    let hdr = tail.first()?.0;
    let layout = decode_layout_ext(hdr)?;
    Some(tail.get(..layout.total_words)?.to_vec())
}

fn build_detached_from_source(
    src: HeapMutCopySrc<'_, '_>,
    root: RawWord,
    target_space: usize,
) -> Result<DetachedRow, HeapErr> {
    build_detached_with(src, root, target_space, LiteralCopy::Shared)
}

/// `erts_debug:copy_shared/2` (`copy_shared_perform`): a copy of `root` on `heap`
/// that keeps its sharing, each object reached twice copied once. With
/// `copy_literals` every occurrence of a module literal is copied, flat, as OTP
/// cannot mark read-only literals as visited; without it they stay references to
/// the literal area.
pub fn copy_shared_to_heap(
    heap: &mut HeapMut<'_>,
    root: RawWord,
    copy_literals: bool,
) -> Result<RawWord, HeapErr> {
    let literals = if copy_literals {
        LiteralCopy::Flat
    } else {
        LiteralCopy::Keep
    };
    let row = build_detached_with(HeapMutCopySrc(heap), root, SPACE_DETACHED, literals)?;
    Ok(copy_term_source_to_heap(KeptLiterals(&row), row.root, heap))
}

/// A `SPACE_DETACHED` row whose references into the literal area are leaves to
/// keep, not row objects to copy. The copy destination must be able to resolve
/// `SPACE_LITERAL` (as a process heap with a literal snapshot can) for such
/// leaves to stay meaningful.
#[derive(Clone, Copy)]
struct KeptLiterals<'a>(&'a DetachedRow);

impl<'a> TermSource<'a> for KeptLiterals<'a> {
    fn ptr_tag(self, w: RawWord) -> Option<u64> {
        if w.ptr_space() == SPACE_LITERAL {
            None
        } else {
            self.0.ptr_tag(w)
        }
    }

    fn object_tail(self, raw: RawWord, expected_ptr_tag: u64) -> Option<&'a [RawWord]> {
        self.0.object_tail(raw, expected_ptr_tag)
    }

    fn refc_slice(self, word: RawWord, bin_id: u32, byte_len: usize) -> Option<&'a [u8]> {
        self.0.refc_slice(word, bin_id, byte_len)
    }

    fn refc_arc_or_copy(
        self,
        word: RawWord,
        bin_id: u32,
        byte_len: usize,
    ) -> Option<Arc<TrackedBinBox>> {
        self.0.refc_arc_or_copy(word, bin_id, byte_len)
    }

    fn each_cold_carrier(
        self,
        word: RawWord,
        slot_idx: u32,
        generation: u32,
        f: &mut dyn FnMut(&ColdRef),
    ) {
        self.0.each_cold_carrier(word, slot_idx, generation, f);
    }
}

/// How a slab copy treats module literals.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum LiteralCopy {
    /// Copied like any other object, once however often reached.
    Shared,
    /// Copied at every occurrence.
    Flat,
    /// Left as references to the literal area.
    Keep,
}

/// Estimates the reachable word bytes and the referenced backing bytes for
/// each distinct source binary slot. Detached rows account for their own
/// retained binary slots, which can share or copy the source backing. This
/// estimate excludes allocation capacity and table storage overhead.
#[must_use]
pub fn estimate_ets_term_bytes(heap: &HeapMut<'_>, root: RawWord) -> usize {
    if is_immediate_word(root) {
        return 0;
    }
    if let Some(tail) = heap.object_tail(root, TAG_TUPLE)
        && let Some(&hdr) = tail.first()
        && (hdr.0 & HDR_SUBTAG_MASK) == HDR_TUPLE
    {
        let arity = RawWord::header_payload(hdr.0);
        if let Some(obj) = tail.get(..1 + arity)
            && obj[1..].iter().all(|&w| is_immediate_word(w))
        {
            return obj.len().saturating_mul(core::mem::size_of::<RawWord>());
        }
    }
    let mut words = 0usize;
    let mut bin_bytes = 0usize;
    let mut seen_ptrs: std::collections::HashSet<u64> = std::collections::HashSet::new();
    let mut seen_bins: std::collections::HashSet<u32> = std::collections::HashSet::new();
    let mut stack = vec![root];
    while let Some(w) = stack.pop() {
        if is_immediate_word(w) || !seen_ptrs.insert(w.0) {
            continue;
        }
        let ptr_tag = w.0 & TAG_MASK;
        let norm_tag = if let Some((orig_tag, _)) = w.as_overflow_ref() {
            orig_tag
        } else {
            ptr_tag
        };
        if norm_tag == TAG_CONS {
            if let Some(pair) = heap.object_tail(w, TAG_CONS).and_then(|s| s.get(..2)) {
                words = words.saturating_add(2);
                stack.push(pair[1]);
                stack.push(pair[0]);
            }
            continue;
        }
        let Some(tail) = heap.object_tail(w, norm_tag) else {
            continue;
        };
        let Some(&hdr) = tail.first() else {
            continue;
        };
        let Some(layout) = decode_layout_ext(hdr.0) else {
            continue;
        };
        words = words.saturating_add(layout.total_words);
        if layout.marks_refc_bin {
            let byte_len = RawWord::header_payload(hdr.0);
            let bin_id = tail.get(1).map_or(u32::MAX, |bw| bw.0 as u32);
            if ptr_tag != TAG_OVERFLOW && w.ptr_space() == SPACE_LITERAL {
                bin_bytes = bin_bytes.saturating_add(byte_len);
            } else if seen_bins.insert(bin_id) {
                bin_bytes = bin_bytes.saturating_add(heap.bins.referenced_bytes(bin_id, byte_len));
            }
        }
        for off in (layout.traced_start..layout.traced_end).rev() {
            if let Some(&child) = tail.get(off) {
                stack.push(child);
            }
        }
    }
    words
        .saturating_mul(core::mem::size_of::<RawWord>())
        .saturating_add(bin_bytes)
}

fn build_detached_with(
    src: HeapMutCopySrc<'_, '_>,
    root: RawWord,
    target_space: usize,
    literals: LiteralCopy,
) -> Result<DetachedRow, HeapErr> {
    if is_immediate_word(root) {
        return Ok(DetachedRow::from_parts(
            Vec::new_in(OriginAlloc::new()),
            Vec::new_in(OriginAlloc::new()),
            Vec::new_in(OriginAlloc::new()),
            root,
        ));
    }
    let keep_literal =
        literals == LiteralCopy::Keep && root.is_direct_ptr() && root.ptr_space() == SPACE_LITERAL;
    if !keep_literal
        && let Some(tail) = src.0.object_tail(root, TAG_TUPLE)
        && let Some(&hdr) = tail.first()
        && (hdr.0 & HDR_SUBTAG_MASK) == HDR_TUPLE
    {
        let arity = RawWord::header_payload(hdr.0);
        if let Some(obj) = tail.get(..1 + arity)
            && obj[1..].iter().all(|&w| is_immediate_word(w))
        {
            return Ok(DetachedRow::from_flat_immediate_tuple(obj, target_space));
        }
    }

    let mut words: EtsWordVec = Vec::with_capacity_in(16, OriginAlloc::new());
    words.push(RawWord::nil());
    let mut shared_bins: EtsBinVec = Vec::new_in(OriginAlloc::new());
    let mut cold_refs: EtsColdVec = Vec::new_in(OriginAlloc::new());
    let mut memo: HashMap<u64, RawWord> = HashMap::new();

    let detached_root = copy_heap_to_slab_with(
        src.0,
        root,
        target_space,
        &mut words,
        &mut shared_bins,
        &mut cold_refs,
        &mut memo,
        literals,
    )?;
    words.shrink_to_fit();
    shared_bins.shrink_to_fit();
    Ok(DetachedRow::from_parts(
        words,
        shared_bins,
        cold_refs,
        detached_root,
    ))
}

pub(crate) fn copy_heap_to_slab_iter(
    heap: &mut HeapMut<'_>,
    root: RawWord,
    target_space: usize,
    words: &mut EtsWordVec,
    shared_bins: &mut EtsBinVec,
    cold_refs: &mut EtsColdVec,
    memo: &mut HashMap<u64, RawWord>,
) -> Result<RawWord, HeapErr> {
    copy_heap_to_slab_with(
        heap,
        root,
        target_space,
        words,
        shared_bins,
        cold_refs,
        memo,
        LiteralCopy::Shared,
    )
}

#[allow(clippy::too_many_arguments)]
fn copy_heap_to_slab_with(
    heap: &mut HeapMut<'_>,
    root: RawWord,
    target_space: usize,
    words: &mut EtsWordVec,
    shared_bins: &mut EtsBinVec,
    cold_refs: &mut EtsColdVec,
    memo: &mut HashMap<u64, RawWord>,
    literals: LiteralCopy,
) -> Result<RawWord, HeapErr> {
    #[inline]
    fn is_src_ptr(w: RawWord) -> Option<u64> {
        let t = w.0 & TAG_MASK;
        if matches!(t, TAG_CONS | TAG_TUPLE | TAG_BOXED) {
            Some(t)
        } else if let Some((orig_tag, _)) = w.as_overflow_ref() {
            if matches!(orig_tag, TAG_CONS | TAG_TUPLE | TAG_BOXED) {
                Some(orig_tag)
            } else {
                None
            }
        } else {
            None
        }
    }

    let Some(_) = is_src_ptr(root) else {
        return Ok(root);
    };

    let mut root_slot = RawWord::nil();
    let mut stack: Vec<(usize, bool, RawWord)> = Vec::new();
    stack.push((0, true, root));

    while let Some((dst_slot_idx, is_root, src_word)) = stack.pop() {
        let literal = src_word.is_direct_ptr() && src_word.ptr_space() == SPACE_LITERAL;
        let remember = !(literal && literals == LiteralCopy::Flat);
        let resolved = if literal && literals == LiteralCopy::Keep {
            src_word
        } else if let Some(ptr_tag) = is_src_ptr(src_word) {
            if let Some(&cached) = memo.get(&src_word.0).filter(|_| remember) {
                cached
            } else if ptr_tag == TAG_CONS {
                let pair = copy_read_tail(heap, src_word, TAG_CONS).ok_or(HeapErr::BadArg)?;
                let dst_idx = words.len();
                words.push(pair[0]);
                words.push(pair[1]);
                let out = RawWord::direct(TAG_CONS, target_space, dst_idx);
                if remember {
                    memo.insert(src_word.0, out);
                }
                stack.push((dst_idx + 1, false, pair[1]));
                stack.push((dst_idx, false, pair[0]));
                out
            } else {
                let obj = copy_read_tail(heap, src_word, ptr_tag).ok_or(HeapErr::BadArg)?;
                let hdr = obj[0];
                let layout = decode_layout_ext(hdr.0).ok_or(HeapErr::BadArg)?;
                if layout.marks_refc_bin {
                    let byte_len = RawWord::header_payload(hdr.0);
                    let src_bin_id = obj[1].0 as u32;
                    let arc = heap
                        .bins
                        .freeze_to_shared(src_bin_id, byte_len)
                        .ok_or(HeapErr::BadArg)?;
                    let slab_bin_id = shared_bins.len() as u32;
                    shared_bins.push(arc);
                    let dst_idx = words.len();
                    words.push(hdr);
                    words.push(RawWord(slab_bin_id as u64));
                    let out = RawWord::direct(ptr_tag, target_space, dst_idx);
                    if remember {
                        memo.insert(src_word.0, out);
                    }
                    out
                } else {
                    if let Some((slot, generation)) = cold_handle_key(&obj) {
                        for_each_cold_carrier(
                            heap.lit,
                            heap.cold,
                            src_word,
                            slot,
                            generation,
                            |cold| push_cold_carrier(cold_refs, cold),
                        );
                    }
                    let dst_idx = words.len();
                    words.extend_from_slice(&obj);
                    let out = RawWord::direct(ptr_tag, target_space, dst_idx);
                    if remember {
                        memo.insert(src_word.0, out);
                    }
                    for off in (layout.traced_start..layout.traced_end).rev() {
                        stack.push((dst_idx + off, false, obj[off]));
                    }
                    out
                }
            }
        } else {
            src_word
        };

        if is_root {
            root_slot = resolved;
        } else {
            words[dst_slot_idx] = resolved;
        }
    }

    Ok(root_slot)
}

#[inline(never)]
#[cold]
fn spill_staged_raw_obj(heap: &mut HeapMut<'_>, ptr_tag: u64, staged: &[RawWord]) -> RawWord {
    cold_path();
    let ov = heap.overflow_mut();
    let idx = ov.words.len();
    ov.words.extend_from_slice(staged);
    RawWord::overflow_ref(ptr_tag, idx)
}

pub(crate) fn copy_term_source_to_heap<'a, S: TermSource<'a>>(
    src: S,
    root: RawWord,
    heap: &mut HeapMut<'_>,
) -> RawWord {
    if !root.is_direct_ptr() {
        return root;
    }

    // Staging-free fast paths for flat immediate tuples and non-traced boxed
    // leaves (`0` template/memo/work `Vec`s): they write straight into young
    // headroom, spilling to the overflow owner only when it is exhausted.
    if let Some(ptr_tag) = src.ptr_tag(root) {
        if ptr_tag == TAG_TUPLE {
            if let Some(tail) = src.object_tail(root, TAG_TUPLE)
                && let Some(&hdr) = tail.first()
                && (hdr.0 & HDR_SUBTAG_MASK) == HDR_TUPLE
            {
                let arity = RawWord::header_payload(hdr.0);
                if let Some(obj) = tail.get(..1 + arity)
                    && obj[1..].iter().all(|&w| is_immediate_word(w))
                {
                    let top = heap.young_top;
                    if let Some(dst) = heap
                        .young
                        .get_mut(top..)
                        .and_then(|s| s.get_mut(..obj.len()))
                    {
                        dst.copy_from_slice(obj);
                        heap.young_top = top + obj.len();
                        return RawWord::direct(TAG_TUPLE, SPACE_YOUNG, top);
                    }
                    return spill_staged_raw_obj(heap, TAG_TUPLE, obj);
                }
            }
        } else if ptr_tag == TAG_BOXED
            && let Some(tail) = src.object_tail(root, TAG_BOXED)
            && let Some(&hdr) = tail.first()
            && let Some(layout) = decode_layout_ext(hdr.0)
            && !layout.marks_refc_bin
            && layout.traced_start >= layout.traced_end
            && let Some(obj) = tail.get(..layout.total_words)
        {
            if let Some((slot, generation)) = cold_handle_key(obj) {
                src.each_cold_carrier(root, slot, generation, &mut |cold| {
                    heap.cold.insert_clone(cold);
                });
            }
            let top = heap.young_top;
            if let Some(dst) = heap
                .young
                .get_mut(top..)
                .and_then(|s| s.get_mut(..obj.len()))
            {
                dst.copy_from_slice(obj);
                heap.young_top = top + obj.len();
                return RawWord::direct(TAG_BOXED, SPACE_YOUNG, top);
            }
            return spill_staged_raw_obj(heap, TAG_BOXED, obj);
        }
    }

    copy_term_source_to_heap_dag(src, root, heap)
}

#[cold]
#[inline(never)]
fn copy_term_source_to_heap_dag<'a, S: TermSource<'a>>(
    src: S,
    root: RawWord,
    heap: &mut HeapMut<'_>,
) -> RawWord {
    enum Frame {
        Enter(RawWord),
        Assemble {
            src_key: u64,
            ptr_tag: u64,
            traced_start: usize,
            traced_end: usize,
            template: Vec<RawWord>,
        },
    }

    let mut memo: HashMap<u64, RawWord> = HashMap::new();
    let mut stack: Vec<Frame> = vec![Frame::Enter(root)];
    let mut results: Vec<RawWord> = Vec::new();

    while let Some(frame) = stack.pop() {
        match frame {
            Frame::Enter(word) => {
                if !word.is_direct_ptr() {
                    results.push(word);
                    continue;
                }
                if let Some(&cached) = memo.get(&word.0) {
                    results.push(cached);
                    continue;
                }
                let Some(ptr_tag) = src.ptr_tag(word) else {
                    results.push(word);
                    continue;
                };
                if ptr_tag == TAG_CONS {
                    let Some(pair) = src.object_tail(word, TAG_CONS).and_then(|s| s.get(..2))
                    else {
                        results.push(word);
                        continue;
                    };
                    let (h, t) = (pair[0], pair[1]);
                    stack.push(Frame::Assemble {
                        src_key: word.0,
                        ptr_tag: TAG_CONS,
                        traced_start: 0,
                        traced_end: 2,
                        template: vec![h, t],
                    });
                    stack.push(Frame::Enter(t));
                    stack.push(Frame::Enter(h));
                    continue;
                }
                let Some(tail) = src.object_tail(word, ptr_tag) else {
                    results.push(word);
                    continue;
                };
                let Some(&hdr) = tail.first() else {
                    results.push(word);
                    continue;
                };
                let Some(layout) = decode_layout_ext(hdr.0) else {
                    results.push(word);
                    continue;
                };
                if layout.marks_refc_bin {
                    let byte_len = RawWord::header_payload(hdr.0);
                    let src_bin_id = tail.get(1).map_or(0, |w| w.0 as u32);
                    let Some(arc) = src.refc_arc_or_copy(word, src_bin_id, byte_len) else {
                        results.push(word);
                        continue;
                    };
                    let dst_bin_id = heap.bins.alloc_shared_arc(arc);
                    heap.note_refc_bin_young(byte_len);
                    let top = heap.young_top;
                    let out =
                        if let Some(dst) = heap.young.get_mut(top..).and_then(|s| s.get_mut(..2)) {
                            dst[0] = RawWord::refc_bin_header(byte_len);
                            dst[1] = RawWord(dst_bin_id as u64);
                            heap.young_top = top + 2;
                            RawWord::direct(TAG_BOXED, SPACE_YOUNG, top)
                        } else {
                            heap.overflow_mut().alloc_refc_bin(byte_len, dst_bin_id)
                        };
                    memo.insert(word.0, out);
                    results.push(out);
                    continue;
                }
                let Some(obj_slice) = tail.get(..layout.total_words) else {
                    results.push(word);
                    continue;
                };
                if layout.traced_start >= layout.traced_end {
                    if let Some((slot, generation)) = cold_handle_key(obj_slice) {
                        src.each_cold_carrier(word, slot, generation, &mut |cold| {
                            heap.cold.insert_clone(cold);
                        });
                    }
                    let top = heap.young_top;
                    let out = if let Some(dst) = heap
                        .young
                        .get_mut(top..)
                        .and_then(|s| s.get_mut(..layout.total_words))
                    {
                        dst.copy_from_slice(obj_slice);
                        heap.young_top = top + layout.total_words;
                        RawWord::direct(ptr_tag, SPACE_YOUNG, top)
                    } else {
                        spill_staged_raw_obj(heap, ptr_tag, obj_slice)
                    };
                    memo.insert(word.0, out);
                    results.push(out);
                    continue;
                }
                let template = obj_slice.to_vec();
                stack.push(Frame::Assemble {
                    src_key: word.0,
                    ptr_tag,
                    traced_start: layout.traced_start,
                    traced_end: layout.traced_end,
                    template,
                });
                for off in (layout.traced_start..layout.traced_end).rev() {
                    stack.push(Frame::Enter(obj_slice[off]));
                }
            }
            Frame::Assemble {
                src_key,
                ptr_tag,
                traced_start,
                traced_end,
                mut template,
            } => {
                let child_count = traced_end - traced_start;
                let base = results.len() - child_count;
                for (i, slot) in template[traced_start..traced_end].iter_mut().enumerate() {
                    *slot = results[base + i];
                }
                results.truncate(base);

                let out = if ptr_tag == TAG_CONS {
                    heap.alloc_cons(template[0], template[1])
                } else {
                    let any_overflow = template.iter().any(|w| (w.0 & TAG_MASK) == TAG_OVERFLOW);
                    let top = heap.young_top;
                    if !any_overflow
                        && let Some(dst) = heap
                            .young
                            .get_mut(top..)
                            .and_then(|s| s.get_mut(..template.len()))
                    {
                        dst.copy_from_slice(&template);
                        heap.young_top = top + template.len();
                        RawWord::direct(ptr_tag, SPACE_YOUNG, top)
                    } else {
                        spill_staged_raw_obj(heap, ptr_tag, &template)
                    }
                };
                memo.insert(src_key, out);
                results.push(out);
            }
        }
    }

    results.pop().unwrap_or(root)
}

// ============================================================================
// Cross-Source `TermSource`: Exact Equality, Comparison, & Structural Hash
// ============================================================================

/// Read abstraction across `HeapMut` (including `TAG_OVERFLOW`), `TurnRead`, `DetachedRow`,
/// and `DirectMatchSpec` `EvalSource`.
pub trait TermSource<'a>: Copy {
    fn ptr_tag(self, w: RawWord) -> Option<u64>;
    fn object_tail(self, raw: RawWord, expected_ptr_tag: u64) -> Option<&'a [RawWord]>;
    fn refc_slice(self, word: RawWord, bin_id: u32, byte_len: usize) -> Option<&'a [u8]>;
    fn refc_arc_or_copy(
        self,
        word: RawWord,
        bin_id: u32,
        byte_len: usize,
    ) -> Option<Arc<TrackedBinBox>>;
    /// Calls `f` with each custody the source holds for the cold handle `(slot_idx, generation)`
    /// stored at `word`, so a copy into a heap can take its own.
    fn each_cold_carrier(
        self,
        word: RawWord,
        slot_idx: u32,
        generation: u32,
        f: &mut dyn FnMut(&ColdRef),
    );
}

impl<'a> TermSource<'a> for &'a HeapMut<'_> {
    #[inline(always)]
    fn ptr_tag(self, w: RawWord) -> Option<u64> {
        let t = w.0 & TAG_MASK;
        if matches!(t, TAG_CONS | TAG_TUPLE | TAG_BOXED) {
            Some(t)
        } else if t == TAG_OVERFLOW {
            let orig = (w.0 >> 3) & TAG_MASK;
            if matches!(orig, TAG_CONS | TAG_TUPLE | TAG_BOXED) {
                Some(orig)
            } else {
                None
            }
        } else {
            None
        }
    }

    #[inline(always)]
    fn object_tail(self, raw: RawWord, expected_ptr_tag: u64) -> Option<&'a [RawWord]> {
        HeapMut::object_tail(self, raw, expected_ptr_tag)
    }

    #[inline(always)]
    fn refc_slice(self, _word: RawWord, bin_id: u32, byte_len: usize) -> Option<&'a [u8]> {
        self.bins.get_slice(bin_id, byte_len)
    }

    fn refc_arc_or_copy(
        self,
        _word: RawWord,
        bin_id: u32,
        byte_len: usize,
    ) -> Option<Arc<TrackedBinBox>> {
        let slice = self.bins.get_slice(bin_id, byte_len)?;
        Some(Arc::new(alloc_tracked_bin_box(slice)))
    }

    fn each_cold_carrier(
        self,
        word: RawWord,
        slot_idx: u32,
        generation: u32,
        f: &mut dyn FnMut(&ColdRef),
    ) {
        for_each_cold_carrier(self.lit, self.cold, word, slot_idx, generation, f);
    }
}

impl<'a, 'turn> TermSource<'a> for &'a TurnRead<'a, 'turn> {
    #[inline(always)]
    fn ptr_tag(self, w: RawWord) -> Option<u64> {
        let t = w.0 & TAG_MASK;
        if matches!(t, TAG_CONS | TAG_TUPLE | TAG_BOXED) {
            Some(t)
        } else {
            None
        }
    }

    #[inline(always)]
    fn object_tail(self, raw: RawWord, expected_ptr_tag: u64) -> Option<&'a [RawWord]> {
        if (raw.0 & TAG_MASK) != expected_ptr_tag {
            return None;
        }
        self.space_slice(raw.0).get((raw.0 >> 5) as usize..)
    }

    #[inline(always)]
    fn refc_slice(self, _word: RawWord, bin_id: u32, byte_len: usize) -> Option<&'a [u8]> {
        self.bins().get_slice(bin_id, byte_len)
    }

    fn refc_arc_or_copy(
        self,
        _word: RawWord,
        bin_id: u32,
        byte_len: usize,
    ) -> Option<Arc<TrackedBinBox>> {
        let slice = self.bins().get_slice(bin_id, byte_len)?;
        Some(Arc::new(alloc_tracked_bin_box(slice)))
    }

    /// A `TurnRead` is a read-only view without the heap's custody table: it serves
    /// comparisons and hashing, never a copy that must keep a handle alive.
    fn each_cold_carrier(
        self,
        _word: RawWord,
        _slot_idx: u32,
        _generation: u32,
        _f: &mut dyn FnMut(&ColdRef),
    ) {
    }
}

impl<'a> TermSource<'a> for &'a DetachedRow {
    #[inline(always)]
    fn ptr_tag(self, w: RawWord) -> Option<u64> {
        let t = w.0 & TAG_MASK;
        if matches!(t, TAG_CONS | TAG_TUPLE | TAG_BOXED) {
            Some(t)
        } else {
            None
        }
    }

    #[inline(always)]
    fn object_tail(self, raw: RawWord, expected_ptr_tag: u64) -> Option<&'a [RawWord]> {
        if (raw.0 & TAG_MASK) != expected_ptr_tag {
            return None;
        }
        self.words.get((raw.0 >> 5) as usize..)
    }

    #[inline(always)]
    fn refc_slice(self, _word: RawWord, bin_id: u32, byte_len: usize) -> Option<&'a [u8]> {
        self.shared_bins.get(bin_id as usize)?.get(..byte_len)
    }

    fn refc_arc_or_copy(
        self,
        _word: RawWord,
        bin_id: u32,
        byte_len: usize,
    ) -> Option<Arc<TrackedBinBox>> {
        let arc = self.shared_bins.get(bin_id as usize)?;
        if byte_len == arc.len() {
            Some(Arc::clone(arc))
        } else {
            Some(Arc::new(alloc_tracked_bin_box(arc.get(..byte_len)?)))
        }
    }

    fn each_cold_carrier(
        self,
        _word: RawWord,
        slot_idx: u32,
        generation: u32,
        f: &mut dyn FnMut(&ColdRef),
    ) {
        row_cold_carriers(self, slot_idx, generation).for_each(f);
    }
}

#[derive(Clone, Copy)]
#[repr(transparent)]
pub(crate) struct CmpSrc<S>(pub(crate) S);

impl<'a, S: TermSource<'a>> crate::compare::CompareSource<'a> for CmpSrc<S> {
    #[inline(always)]
    fn ptr_tag(self, w: RawWord) -> Option<u64> {
        self.0.ptr_tag(w)
    }

    #[inline(always)]
    fn object_tail(self, raw: RawWord, expected_ptr_tag: u64) -> Option<&'a [RawWord]> {
        self.0.object_tail(raw, expected_ptr_tag)
    }

    #[inline(always)]
    fn refc_slice(self, word: RawWord, bin_id: u32, byte_len: usize) -> Option<&'a [u8]> {
        self.0.refc_slice(word, bin_id, byte_len)
    }
}

#[inline(always)]
const fn splitmix64(mut x: u64) -> u64 {
    x = x.wrapping_add(0x9E37_79B9_7F4A_7C15);
    x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    x ^ (x >> 31)
}

#[inline(always)]
const fn mix_hash(acc: u64, val: u64) -> u64 {
    splitmix64(acc ^ val.wrapping_mul(0x9E37_79B9_7F4A_7C15))
}

const HASH_SEED: u64 = 0x517C_C1B7_2722_0A95;

/// Canonical structural value hash (`=:=` terms hash alike when `funs` is the VM's fun
/// table). Never hashes heap pointer addresses, and uses an explicit work stack (`0` Rust
/// recursion).
#[inline]
pub fn hash_term_exact<'a, S: TermSource<'a>>(
    src: S,
    root: RawWord,
    funs: Option<&FunIdentityTable>,
) -> u64 {
    if !root.is_direct_ptr() && (root.0 & TAG_MASK) != TAG_OVERFLOW {
        return root.phash2_mix32() as u64;
    }
    hash_term_exact_slow(src, root, funs)
}

#[cold]
#[inline(never)]
fn hash_term_exact_slow<'a, S: TermSource<'a>>(
    src: S,
    root: RawWord,
    funs: Option<&FunIdentityTable>,
) -> u64 {
    enum HashFrame {
        Visit(RawWord),
        MapAfterKey {
            outer_acc: u64,
            map_len: usize,
            xor_acc: u64,
            sum_acc: u64,
            cur_val: RawWord,
            rem_pairs: std::vec::IntoIter<(RawWord, RawWord)>,
        },
        MapAfterVal {
            outer_acc: u64,
            map_len: usize,
            xor_acc: u64,
            sum_acc: u64,
            key_hash: u64,
            rem_pairs: std::vec::IntoIter<(RawWord, RawWord)>,
        },
    }

    cold_path();
    let csrc = CmpSrc(src);
    let mut acc: u64 = HASH_SEED;
    let mut stack: Vec<HashFrame> = vec![HashFrame::Visit(root)];

    while let Some(frame) = stack.pop() {
        match frame {
            HashFrame::MapAfterKey {
                outer_acc,
                map_len,
                xor_acc,
                sum_acc,
                cur_val,
                rem_pairs,
            } => {
                let key_hash = acc;
                acc = HASH_SEED;
                stack.push(HashFrame::MapAfterVal {
                    outer_acc,
                    map_len,
                    xor_acc,
                    sum_acc,
                    key_hash,
                    rem_pairs,
                });
                stack.push(HashFrame::Visit(cur_val));
            }
            HashFrame::MapAfterVal {
                outer_acc,
                map_len,
                mut xor_acc,
                mut sum_acc,
                key_hash,
                mut rem_pairs,
            } => {
                let val_hash = acc;
                let pair_h = splitmix64(key_hash ^ splitmix64(val_hash));
                xor_acc ^= pair_h;
                sum_acc = sum_acc.wrapping_add(pair_h);
                if let Some((next_k, next_v)) = rem_pairs.next() {
                    acc = HASH_SEED;
                    stack.push(HashFrame::MapAfterKey {
                        outer_acc,
                        map_len,
                        xor_acc,
                        sum_acc,
                        cur_val: next_v,
                        rem_pairs,
                    });
                    stack.push(HashFrame::Visit(next_k));
                } else {
                    let h1 = mix_hash(outer_acc, 0x4A90_0000 ^ (map_len as u64));
                    let h2 = mix_hash(h1, xor_acc);
                    acc = mix_hash(h2, sum_acc);
                }
            }
            HashFrame::Visit(cur) => {
                let Some(pt) = src.ptr_tag(cur) else {
                    acc = mix_hash(acc, splitmix64(cur.0));
                    continue;
                };
                match pt {
                    TAG_CONS => {
                        acc = mix_hash(acc, 0xC051_0001);
                        if let Some(pair) = src.object_tail(cur, TAG_CONS).and_then(|s| s.get(..2))
                        {
                            stack.push(HashFrame::Visit(pair[1]));
                            stack.push(HashFrame::Visit(pair[0]));
                        }
                    }
                    TAG_TUPLE => {
                        let Some(tail) = src.object_tail(cur, TAG_TUPLE) else {
                            continue;
                        };
                        let arity = tail.first().map_or(0, |h| RawWord::header_payload(h.0));
                        acc = mix_hash(acc, 0x7091_0000 ^ (arity as u64));
                        if let Some(elems) = tail.get(1..1 + arity) {
                            for &e in elems.iter().rev() {
                                stack.push(HashFrame::Visit(e));
                            }
                        }
                    }
                    _ => {
                        let Some(tail) = src.object_tail(cur, TAG_BOXED) else {
                            continue;
                        };
                        let Some(&hdr_w) = tail.first() else {
                            continue;
                        };
                        let hdr = hdr_w.0;
                        match hdr & HDR_SUBTAG_MASK {
                            HDR_FLOAT => {
                                let bits = tail.get(1).map_or(0, |w| w.0);
                                acc = mix_hash(acc, 0xF10A_7000);
                                acc = mix_hash(acc, bits);
                            }
                            HDR_BIG_INT => {
                                let len = RawWord::header_payload(hdr);
                                let neg = RawWord::big_int_is_negative(hdr);
                                acc = mix_hash(
                                    acc,
                                    0xB161_0000 ^ u64::from(neg) ^ ((len as u64) << 1),
                                );
                                if let Some(limbs) = tail.get(1..1 + len) {
                                    for &l in limbs {
                                        acc = mix_hash(acc, l.0);
                                    }
                                }
                            }
                            HDR_HEAP_BIN | HDR_REFC_BIN | HDR_SUB_BIN => {
                                if let Some(bs) = extract_bitstring(csrc, cur) {
                                    acc = mix_hash(acc, 0xB175_0000 ^ (bs.bit_len as u64));
                                    let full_bytes = bs.bit_len >> 3;
                                    for i in 0..full_bytes {
                                        let b = bs.read_bits_msb(i * 8, 8) >> 56;
                                        acc = mix_hash(acc, b);
                                    }
                                    let rem = bs.bit_len & 7;
                                    if rem > 0 {
                                        let tail_bits = bs.read_bits_msb(full_bytes * 8, rem);
                                        acc = mix_hash(acc, tail_bits ^ (rem as u64));
                                    }
                                }
                            }
                            HDR_FLATMAP | HDR_HAMT_NODE => {
                                let pairs = collect_map_pairs(csrc, cur);
                                let map_len = pairs.len();
                                let mut iter = pairs.into_iter();
                                if let Some((first_k, first_v)) = iter.next() {
                                    let outer_acc = acc;
                                    acc = HASH_SEED;
                                    stack.push(HashFrame::MapAfterKey {
                                        outer_acc,
                                        map_len,
                                        xor_acc: 0,
                                        sum_acc: 0,
                                        cur_val: first_v,
                                        rem_pairs: iter,
                                    });
                                    stack.push(HashFrame::Visit(first_k));
                                } else {
                                    let h1 = mix_hash(acc, 0x4A90_0000);
                                    let h2 = mix_hash(h1, 0);
                                    acc = mix_hash(h2, 0);
                                }
                            }
                            HDR_LOCAL_REF => {
                                let id = tail.get(1).map_or(0, |w| w.0);
                                acc = mix_hash(acc, 0x2EF0_0001);
                                acc = mix_hash(acc, id);
                            }
                            HDR_EXTERNAL_ID
                                if let Some((slot, ids, _)) =
                                    dreamvm_core_word::erly_bridge::external_ref_parts(tail) =>
                            {
                                // Equal references hash alike whichever layout holds them.
                                acc = mix_hash(acc, 0x2EF0_0002);
                                acc = mix_hash(acc, u64::from(slot.0));
                                for id in ids {
                                    acc = mix_hash(acc, u64::from(id));
                                }
                            }
                            HDR_EXTERNAL_ID | HDR_COLD_HANDLE => {
                                let w1 = tail.get(1).map_or(0, |w| w.0);
                                acc = mix_hash(acc, hdr);
                                acc = mix_hash(acc, w1);
                            }
                            HDR_CLOSURE => {
                                acc = mix_hash(acc, 0xC105_0000);
                                let key = FunKey::of(csrc, tail, funs);
                                key.hash_words(|w| acc = mix_hash(acc, w));
                                for &e in key.env().iter().rev() {
                                    stack.push(HashFrame::Visit(e));
                                }
                            }
                            HDR_NATIVE_REC => {
                                let arity = RawWord::header_payload(hdr);
                                acc = mix_hash(acc, 0x4E52_0000);
                                acc = mix_hash(acc, hdr);
                                acc = mix_hash(acc, tail.get(1).map_or(0, |w| w.0));
                                if arity > 0
                                    && let Some(&kw) = tail.get(2)
                                    && let Some(ks) = src
                                        .object_tail(kw, TAG_TUPLE)
                                        .and_then(|t| t.get(1..1 + arity))
                                {
                                    for &k in ks {
                                        acc = mix_hash(acc, k.0);
                                    }
                                }
                                if let Some(vals) = tail.get(3..3 + arity) {
                                    for &v in vals.iter().rev() {
                                        stack.push(HashFrame::Visit(v));
                                    }
                                }
                            }
                            _ => {
                                acc = mix_hash(acc, hdr);
                            }
                        }
                    }
                }
            }
        }
    }
    acc
}

/// Cross-source exact structural equality (`=:=`, OTP 29), resolving local closures via `atoms`.
///
/// Precondition: `a` must resolve in `sa`, `b` must resolve in `sb`, and both sources
/// must share the single VM atom, node, and fun namespace in `atoms`.
#[inline(always)]
pub fn term_eq_exact_cross<'a, 'b, SA: TermSource<'a>, SB: TermSource<'b>>(
    sa: SA,
    a: RawWord,
    sb: SB,
    b: RawWord,
    atoms: Option<&AtomTable>,
) -> bool {
    beam_eq_exact_cross(CmpSrc(sa), a, CmpSrc(sb), b, atoms)
}

/// Cross-source OTP 29 total term comparison (`exact == true` for `=:=`/map-key order;
/// `exact == false` for `==`, `<`, `=<`, `>`, `>=`, and `ordered_set`), delegating to
/// `compare::beam_cmp_cross`. `atoms` carries this VM's node and fun tables, so pids,
/// ports, references and local funs order as the general term order puts them.
///
/// Precondition: `a` must resolve in `sa`, `b` must resolve in `sb`, and both sources
/// must share a single VM atom, node, and fun namespace.
#[inline]
pub fn term_cmp_cross<'a, 'b, 's, SA: TermSource<'a>, SB: TermSource<'b>>(
    sa: SA,
    a: RawWord,
    sb: SB,
    b: RawWord,
    exact: bool,
    resolve_atom: Option<&dyn Fn(u32) -> &'s str>,
    atoms: Option<&AtomTable>,
) -> Ordering {
    beam_cmp_cross(CmpSrc(sa), a, CmpSrc(sb), b, exact, resolve_atom, atoms)
}

pub(crate) fn map_lookup_exact<'a, 'b, SM: TermSource<'a>, SK: TermSource<'b>>(
    sm: SM,
    map: RawWord,
    sk: SK,
    key: RawWord,
    atoms: Option<&AtomTable>,
) -> Option<RawWord> {
    let tail = sm.object_tail(map, TAG_BOXED)?;
    let hdr = tail.first()?.0;
    match hdr & HDR_SUBTAG_MASK {
        HDR_FLATMAP | HDR_HAMT_NODE => {
            for (k, v) in collect_map_pairs(CmpSrc(sm), map) {
                if term_eq_exact_cross(sm, k, sk, key, atoms) {
                    return Some(v);
                }
            }
            None
        }
        _ => None,
    }
}

// ============================================================================
// Sharded Set & Bag/DuplicateBag Storage (`OriginAlloc<Ets>`)
// ============================================================================

#[inline(always)]
const fn inline_key_of(w: RawWord) -> RawWord {
    if is_immediate_word(w) {
        w
    } else {
        RawWord::NON_VALUE
    }
}

struct SetEntry {
    key_hash: u64,
    inline_key: RawWord,
    key_word: RawWord,
    row: DetachedRow,
}

/// Key identity retained on a hash-table tombstone while `safe_fixtable(T, true)` is active.
struct FixedTombstoneKey {
    key_hash: u64,
    inline_key: RawWord,
    key_word: RawWord,
    /// `None` when `inline_key` holds an immediate key; `Some(row)` when the key is boxed.
    boxed_row: Option<DetachedRow>,
}

impl FixedTombstoneKey {
    fn from_entry(
        key_hash: u64,
        inline_key: RawWord,
        key_word: RawWord,
        row: &DetachedRow,
    ) -> Self {
        if !inline_key.is_non_value() {
            Self {
                key_hash,
                inline_key,
                key_word: inline_key,
                boxed_row: None,
            }
        } else {
            let (key_row, extracted_word) = row.extract_key_only_pivot(key_word);
            Self {
                key_hash,
                inline_key,
                key_word: extracted_word,
                boxed_row: Some(key_row),
            }
        }
    }

    #[inline]
    fn matches_immediate(&self, key: RawWord) -> bool {
        !self.inline_key.is_non_value() && self.inline_key == key
    }

    #[inline]
    fn matches_source<'a, S: TermSource<'a>>(
        &self,
        src: S,
        key: RawWord,
        key_hash: u64,
        atoms: Option<&AtomTable>,
    ) -> bool {
        if !self.inline_key.is_non_value() {
            return src.ptr_tag(key).is_none() && self.inline_key == key;
        }
        self.key_hash == key_hash
            && self
                .boxed_row
                .as_ref()
                .is_some_and(|r| term_eq_exact_cross(r, self.key_word, src, key, atoms))
    }
}

enum SetSlot {
    Empty,
    Tombstone,
    FixedTombstone(FixedTombstoneKey),
    Occupied(SetEntry),
}

pub struct SetShard {
    slots: Box<[SetSlot], OriginAlloc<Ets>>,
    fixed_overflow: Vec<SetSlot, OriginAlloc<Ets>>,
    len: usize,
    overflow_len: usize,
    tombstones: usize,
    word_count: usize,
}

fn alloc_empty_set_slots(cap: usize) -> Box<[SetSlot], OriginAlloc<Ets>> {
    let mut vec: Vec<SetSlot, OriginAlloc<Ets>> = Vec::with_capacity_in(cap, OriginAlloc::new());
    vec.resize_with(cap, || SetSlot::Empty);
    vec.into_boxed_slice()
}

impl Default for SetShard {
    fn default() -> Self {
        Self::with_capacity_pow2(16)
    }
}

impl SetShard {
    /// Rounds `cap` up to a power of two with a minimum of eight slots. Slot
    /// representability and the backing allocation itself follow the Rust `Vec`
    /// operations (allocation failure aborts, as everywhere in this engine).
    pub fn with_capacity_pow2(cap: usize) -> Self {
        let cap = cap.next_power_of_two().max(8);
        Self {
            slots: alloc_empty_set_slots(cap),
            fixed_overflow: Vec::new_in(OriginAlloc::new()),
            len: 0,
            overflow_len: 0,
            tombstones: 0,
            word_count: 0,
        }
    }

    #[inline(always)]
    fn slot_count(&self) -> usize {
        self.slots.len() + self.fixed_overflow.len()
    }

    #[inline(always)]
    fn slot_at(&self, idx: usize) -> Option<&SetSlot> {
        if idx < self.slots.len() {
            self.slots.get(idx)
        } else {
            self.fixed_overflow.get(idx - self.slots.len())
        }
    }

    #[inline(always)]
    fn slot_at_mut(&mut self, idx: usize) -> Option<&mut SetSlot> {
        if idx < self.slots.len() {
            self.slots.get_mut(idx)
        } else {
            self.fixed_overflow.get_mut(idx - self.slots.len())
        }
    }

    #[inline]
    fn iter_slots(
        &self,
    ) -> core::iter::Chain<core::slice::Iter<'_, SetSlot>, core::slice::Iter<'_, SetSlot>> {
        self.slots.iter().chain(self.fixed_overflow.iter())
    }

    /// Looks up an immediate element without materializing the row into a heap.
    #[inline(always)]
    pub fn lookup_element_imm(&self, key: RawWord, pos_1based: usize) -> Option<RawWord> {
        if !is_immediate_word(key) || pos_1based == 0 {
            return None;
        }
        self.lookup_imm_by_hash(key, key.phash2_mix32() as u64, pos_1based)
    }

    #[inline(always)]
    fn lookup_imm_by_hash(
        &self,
        key: RawWord,
        key_hash: u64,
        pos_1based: usize,
    ) -> Option<RawWord> {
        let idx = self.find_immediate_slot(key, key_hash)?;
        let SetSlot::Occupied(e) = self.slot_at(idx)? else {
            return None;
        };
        let elem = e.row.root_tuple_element_1based(pos_1based)?;
        if elem.is_direct_ptr() {
            None
        } else {
            Some(elem)
        }
    }

    #[inline(always)]
    fn find_immediate_slot(&self, key: RawWord, key_hash: u64) -> Option<usize> {
        let mask = self.slots.len().wrapping_sub(1);
        if mask == usize::MAX {
            return None;
        }
        let mut idx = ((key_hash >> 4) as usize) & mask;
        for _ in 0..self.slots.len() {
            match self.slots.get(idx)? {
                SetSlot::Occupied(e) if e.inline_key == key => return Some(idx),
                SetSlot::Occupied(_) | SetSlot::Tombstone | SetSlot::FixedTombstone(_) => {
                    idx = (idx + 1) & mask;
                }
                SetSlot::Empty => break,
            }
        }
        if !self.fixed_overflow.is_empty() {
            for (oi, slot) in self.fixed_overflow.iter().enumerate() {
                if let SetSlot::Occupied(e) = slot
                    && e.inline_key == key
                {
                    return Some(self.slots.len() + oi);
                }
            }
        }
        None
    }

    #[inline(always)]
    fn update_counter_small_in_place(
        &mut self,
        key: RawWord,
        key_hash: u64,
        pos_1based: usize,
        incr: i64,
    ) -> Option<RawWord> {
        let idx = self.find_immediate_slot(key, key_hash)?;
        let SetSlot::Occupied(entry) = self.slot_at_mut(idx)? else {
            return None;
        };
        let root_idx = entry.row.root.ptr_index();
        let hdr = entry.row.words.get(root_idx)?.0;
        if (hdr & HDR_SUBTAG_MASK) != HDR_TUPLE {
            return None;
        }
        let arity = RawWord::header_payload(hdr);
        if pos_1based > arity {
            return None;
        }
        let word_slot = entry.row.words.get_mut(root_idx.checked_add(pos_1based)?)?;
        let old = word_slot.as_small()?;
        let new_val = old.checked_add(incr)?;
        if !(SMALL_MIN..=SMALL_MAX).contains(&new_val) {
            return None;
        }
        let res = RawWord::small(new_val);
        *word_slot = res;
        Some(res)
    }

    #[inline]
    fn find_slot_index<'a, S: TermSource<'a>>(
        &self,
        src: S,
        key: RawWord,
        key_hash: u64,
        atoms: Option<&AtomTable>,
    ) -> Option<usize> {
        if src.ptr_tag(key).is_none() {
            return self.find_immediate_slot(key, key_hash);
        }
        let mask = self.slots.len().wrapping_sub(1);
        if mask == usize::MAX {
            return None;
        }
        let mut idx = ((key_hash >> 4) as usize) & mask;
        for _ in 0..self.slots.len() {
            match self.slots.get(idx)? {
                SetSlot::Occupied(e)
                    if e.inline_key.is_non_value()
                        && e.key_hash == key_hash
                        && term_eq_exact_cross(&e.row, e.key_word, src, key, atoms) =>
                {
                    return Some(idx);
                }
                SetSlot::Occupied(_) | SetSlot::Tombstone | SetSlot::FixedTombstone(_) => {
                    idx = (idx + 1) & mask;
                }
                SetSlot::Empty => break,
            }
        }
        if !self.fixed_overflow.is_empty() {
            for (oi, slot) in self.fixed_overflow.iter().enumerate() {
                if let SetSlot::Occupied(e) = slot
                    && e.inline_key.is_non_value()
                    && e.key_hash == key_hash
                    && term_eq_exact_cross(&e.row, e.key_word, src, key, atoms)
                {
                    return Some(self.slots.len() + oi);
                }
            }
        }
        None
    }

    /// Finds the exact slot index of `key` whether currently live or retained as a
    /// `FixedTombstone` while `safe_fixtable(T, true)` is active.
    #[inline]
    fn find_slot_or_fixed_tombstone_index<'a, S: TermSource<'a>>(
        &self,
        src: S,
        key: RawWord,
        key_hash: u64,
        atoms: Option<&AtomTable>,
    ) -> Option<usize> {
        let is_imm = src.ptr_tag(key).is_none();
        let mask = self.slots.len().wrapping_sub(1);
        if mask == usize::MAX {
            return None;
        }
        let mut idx = ((key_hash >> 4) as usize) & mask;
        for _ in 0..self.slots.len() {
            match self.slots.get(idx)? {
                SetSlot::Occupied(e)
                    if if is_imm {
                        e.inline_key == key
                    } else {
                        e.inline_key.is_non_value()
                            && e.key_hash == key_hash
                            && term_eq_exact_cross(&e.row, e.key_word, src, key, atoms)
                    } =>
                {
                    return Some(idx);
                }
                SetSlot::FixedTombstone(ft)
                    if if is_imm {
                        ft.matches_immediate(key)
                    } else {
                        ft.matches_source(src, key, key_hash, atoms)
                    } =>
                {
                    return Some(idx);
                }
                SetSlot::Occupied(_) | SetSlot::Tombstone | SetSlot::FixedTombstone(_) => {
                    idx = (idx + 1) & mask;
                }
                SetSlot::Empty => break,
            }
        }
        if !self.fixed_overflow.is_empty() {
            for (oi, slot) in self.fixed_overflow.iter().enumerate() {
                match slot {
                    SetSlot::Occupied(e)
                        if if is_imm {
                            e.inline_key == key
                        } else {
                            e.inline_key.is_non_value()
                                && e.key_hash == key_hash
                                && term_eq_exact_cross(&e.row, e.key_word, src, key, atoms)
                        } =>
                    {
                        return Some(self.slots.len() + oi);
                    }
                    SetSlot::FixedTombstone(ft)
                        if if is_imm {
                            ft.matches_immediate(key)
                        } else {
                            ft.matches_source(src, key, key_hash, atoms)
                        } =>
                    {
                        return Some(self.slots.len() + oi);
                    }
                    _ => {}
                }
            }
        }
        None
    }

    fn rehash(&mut self, next_cap: usize, atoms: Option<&AtomTable>) {
        cold_path();
        let prev = core::mem::replace(&mut self.slots, alloc_empty_set_slots(next_cap));
        let prev_overflow =
            core::mem::replace(&mut self.fixed_overflow, Vec::new_in(OriginAlloc::new()));
        self.len = 0;
        self.overflow_len = 0;
        self.tombstones = 0;
        self.word_count = 0;
        for slot in prev.into_vec().into_iter().chain(prev_overflow) {
            if let SetSlot::Occupied(entry) = slot {
                let (_, _, retired) = self.insert_entry_no_grow(entry, atoms, false);
                debug_assert!(retired.is_none(), "rehash moves unique keys");
            }
        }
    }

    fn maybe_grow(&mut self, atoms: Option<&AtomTable>) {
        if (self.len + self.tombstones + 1) * 2 > self.slots.len()
            || !self.fixed_overflow.is_empty()
        {
            let min_cap = (self.len.saturating_add(1) * 2).next_power_of_two().max(16);
            let next_cap = if (self.len + 1) * 4 <= self.slots.len() {
                self.slots.len().max(min_cap)
            } else {
                (self.slots.len() * 2).max(min_cap)
            };
            self.rehash(next_cap, atoms);
        }
    }

    fn unfix_cleanup(&mut self, atoms: Option<&AtomTable>) {
        let has_fixed_tombstones = self
            .slots
            .iter()
            .any(|s| matches!(s, SetSlot::FixedTombstone(_)));
        let needs_rehash = has_fixed_tombstones
            || !self.fixed_overflow.is_empty()
            || (self.len + self.tombstones + 1) * 2 > self.slots.len();
        if needs_rehash {
            let min_cap = (self.len.saturating_add(1) * 2).next_power_of_two().max(16);
            let next_cap = self.slots.len().max(min_cap);
            self.rehash(next_cap, atoms);
        }
    }

    fn insert_entry_no_grow(
        &mut self,
        entry: SetEntry,
        atoms: Option<&AtomTable>,
        fixed: bool,
    ) -> (i64, i64, Option<DetachedRow>) {
        let mask = self.slots.len() - 1;
        let mut idx = ((entry.key_hash >> 4) as usize) & mask;
        let mut first_plain_tombstone: Option<usize> = None;
        let mut matching_fixed_tombstone: Option<usize> = None;
        let new_words = entry.row.words.len();
        let entry_is_imm = !entry.inline_key.is_non_value();
        let mut empty_idx: Option<usize> = None;
        for _ in 0..self.slots.len() {
            match &mut self.slots[idx] {
                SetSlot::Occupied(cur)
                    if if entry_is_imm {
                        cur.inline_key == entry.inline_key
                    } else {
                        cur.inline_key.is_non_value()
                            && cur.key_hash == entry.key_hash
                            && term_eq_exact_cross(
                                &cur.row,
                                cur.key_word,
                                &entry.row,
                                entry.key_word,
                                atoms,
                            )
                    } =>
                {
                    let old_words = cur.row.words.len();
                    self.word_count = self.word_count + new_words - old_words;
                    let old = core::mem::replace(cur, entry);
                    return (0, new_words as i64 - old_words as i64, Some(old.row));
                }
                SetSlot::Occupied(_) => idx = (idx + 1) & mask,
                SetSlot::Tombstone => {
                    if first_plain_tombstone.is_none() {
                        first_plain_tombstone = Some(idx);
                    }
                    idx = (idx + 1) & mask;
                }
                SetSlot::FixedTombstone(ft) => {
                    if matching_fixed_tombstone.is_none()
                        && if entry_is_imm {
                            ft.matches_immediate(entry.inline_key)
                        } else {
                            ft.matches_source(&entry.row, entry.key_word, entry.key_hash, atoms)
                        }
                    {
                        matching_fixed_tombstone = Some(idx);
                    } else if !fixed && first_plain_tombstone.is_none() {
                        first_plain_tombstone = Some(idx);
                    }
                    idx = (idx + 1) & mask;
                }
                SetSlot::Empty => {
                    empty_idx = Some(idx);
                    break;
                }
            }
        }

        if !self.fixed_overflow.is_empty() {
            let mut overflow_fixed_tombstone: Option<usize> = None;
            for (oi, slot) in self.fixed_overflow.iter_mut().enumerate() {
                match slot {
                    SetSlot::Occupied(cur)
                        if if entry_is_imm {
                            cur.inline_key == entry.inline_key
                        } else {
                            cur.inline_key.is_non_value()
                                && cur.key_hash == entry.key_hash
                                && term_eq_exact_cross(
                                    &cur.row,
                                    cur.key_word,
                                    &entry.row,
                                    entry.key_word,
                                    atoms,
                                )
                        } =>
                    {
                        let old_words = cur.row.words.len();
                        self.word_count = self.word_count + new_words - old_words;
                        let old = core::mem::replace(cur, entry);
                        return (0, new_words as i64 - old_words as i64, Some(old.row));
                    }
                    SetSlot::FixedTombstone(ft)
                        if overflow_fixed_tombstone.is_none()
                            && if entry_is_imm {
                                ft.matches_immediate(entry.inline_key)
                            } else {
                                ft.matches_source(&entry.row, entry.key_word, entry.key_hash, atoms)
                            } =>
                    {
                        overflow_fixed_tombstone = Some(oi);
                    }
                    _ => {}
                }
            }
            if let Some(oi) = overflow_fixed_tombstone {
                self.fixed_overflow[oi] = SetSlot::Occupied(entry);
                self.len += 1;
                self.overflow_len += 1;
                self.word_count += new_words;
                return (1, new_words as i64, None);
            }
        }

        if let Some(target) = matching_fixed_tombstone.or(first_plain_tombstone) {
            self.tombstones -= 1;
            self.slots[target] = SetSlot::Occupied(entry);
            self.len += 1;
            self.word_count += new_words;
            return (1, new_words as i64, None);
        }

        let slots_occupied = self.len - self.overflow_len;
        if let Some(target) = empty_idx
            && slots_occupied + self.tombstones + 1 < self.slots.len()
        {
            self.slots[target] = SetSlot::Occupied(entry);
            self.len += 1;
            self.word_count += new_words;
            return (1, new_words as i64, None);
        }

        debug_assert!(
            fixed,
            "unfixed SetShard should have grown before filling slots"
        );
        self.fixed_overflow.push(SetSlot::Occupied(entry));
        self.len += 1;
        self.overflow_len += 1;
        self.word_count += new_words;
        (1, new_words as i64, None)
    }

    fn insert_row(
        &mut self,
        key_hash: u64,
        key_word: RawWord,
        row: DetachedRow,
        atoms: Option<&AtomTable>,
        fixed: bool,
    ) -> (i64, i64, Option<DetachedRow>) {
        if !fixed {
            self.maybe_grow(atoms);
        }
        self.insert_entry_no_grow(
            SetEntry {
                key_hash,
                inline_key: inline_key_of(key_word),
                key_word,
                row,
            },
            atoms,
            fixed,
        )
    }

    /// Upserts a flat tuple, reusing the word buffer for rows without
    /// external backing.
    #[inline]
    fn upsert_flat_immediate_tuple(
        &mut self,
        key_hash: u64,
        key_word: RawWord,
        obj: &[RawWord],
        fixed: bool,
    ) -> (i64, i64, Option<DetachedRow>) {
        let mask = self.slots.len() - 1;
        let mut idx = ((key_hash >> 4) as usize) & mask;
        for _ in 0..self.slots.len() {
            match &mut self.slots[idx] {
                SetSlot::Occupied(cur) if cur.inline_key == key_word => {
                    let old_words = cur.row.words.len();
                    let retired = cur.row.overwrite_with_flat_immediate_tuple(obj);
                    let new_words = cur.row.words.len();
                    cur.key_word = key_word;
                    self.word_count = self.word_count + new_words - old_words;
                    return (0, new_words as i64 - old_words as i64, retired);
                }
                SetSlot::Occupied(_) | SetSlot::Tombstone | SetSlot::FixedTombstone(_) => {
                    idx = (idx + 1) & mask;
                }
                SetSlot::Empty => break,
            }
        }
        let row = DetachedRow::from_flat_immediate_tuple(obj, SPACE_DETACHED);
        self.insert_row(key_hash, key_word, row, None, fixed)
    }

    fn remove_at(&mut self, idx: usize, fixed: bool) -> Option<DetachedRow> {
        let in_overflow = idx >= self.slots.len();
        let slot = self.slot_at_mut(idx)?;
        let prev = core::mem::replace(slot, SetSlot::Tombstone);
        if let SetSlot::Occupied(entry) = prev {
            if fixed {
                let ft = FixedTombstoneKey::from_entry(
                    entry.key_hash,
                    entry.inline_key,
                    entry.key_word,
                    &entry.row,
                );
                *slot = SetSlot::FixedTombstone(ft);
            }
            self.len -= 1;
            if in_overflow {
                self.overflow_len -= 1;
            } else {
                self.tombstones += 1;
            }
            self.word_count -= entry.row.words.len();
            Some(entry.row)
        } else {
            *slot = prev;
            None
        }
    }
}

struct BagEntry {
    key_hash: u64,
    inline_key: RawWord,
    key_word: RawWord,
    rows: Vec<DetachedRow, OriginAlloc<Ets>>,
}

enum BagSlot {
    Empty,
    Tombstone,
    FixedTombstone(FixedTombstoneKey),
    Occupied(BagEntry),
}

struct BagShard {
    slots: Box<[BagSlot], OriginAlloc<Ets>>,
    fixed_overflow: Vec<BagSlot, OriginAlloc<Ets>>,
    key_count: usize,
    overflow_key_count: usize,
    tombstones: usize,
    row_count: usize,
    word_count: usize,
}

fn alloc_empty_bag_slots(cap: usize) -> Box<[BagSlot], OriginAlloc<Ets>> {
    let mut vec: Vec<BagSlot, OriginAlloc<Ets>> = Vec::with_capacity_in(cap, OriginAlloc::new());
    vec.resize_with(cap, || BagSlot::Empty);
    vec.into_boxed_slice()
}

impl Default for BagShard {
    fn default() -> Self {
        Self::with_capacity_pow2(16)
    }
}

impl BagShard {
    fn with_capacity_pow2(cap: usize) -> Self {
        let cap = cap.next_power_of_two().max(8);
        Self {
            slots: alloc_empty_bag_slots(cap),
            fixed_overflow: Vec::new_in(OriginAlloc::new()),
            key_count: 0,
            overflow_key_count: 0,
            tombstones: 0,
            row_count: 0,
            word_count: 0,
        }
    }

    #[inline(always)]
    fn slot_count(&self) -> usize {
        self.slots.len() + self.fixed_overflow.len()
    }

    #[inline(always)]
    fn slot_at(&self, idx: usize) -> Option<&BagSlot> {
        if idx < self.slots.len() {
            self.slots.get(idx)
        } else {
            self.fixed_overflow.get(idx - self.slots.len())
        }
    }

    #[inline(always)]
    fn slot_at_mut(&mut self, idx: usize) -> Option<&mut BagSlot> {
        if idx < self.slots.len() {
            self.slots.get_mut(idx)
        } else {
            self.fixed_overflow.get_mut(idx - self.slots.len())
        }
    }

    #[inline]
    fn iter_slots(
        &self,
    ) -> core::iter::Chain<core::slice::Iter<'_, BagSlot>, core::slice::Iter<'_, BagSlot>> {
        self.slots.iter().chain(self.fixed_overflow.iter())
    }

    #[inline(always)]
    fn find_immediate_slot(&self, key: RawWord, key_hash: u64) -> Option<usize> {
        let mask = self.slots.len().wrapping_sub(1);
        if mask == usize::MAX {
            return None;
        }
        let mut idx = ((key_hash >> 4) as usize) & mask;
        for _ in 0..self.slots.len() {
            match self.slots.get(idx)? {
                BagSlot::Occupied(e) if e.inline_key == key => return Some(idx),
                BagSlot::Occupied(_) | BagSlot::Tombstone | BagSlot::FixedTombstone(_) => {
                    idx = (idx + 1) & mask;
                }
                BagSlot::Empty => break,
            }
        }
        if !self.fixed_overflow.is_empty() {
            for (oi, slot) in self.fixed_overflow.iter().enumerate() {
                if let BagSlot::Occupied(e) = slot
                    && e.inline_key == key
                {
                    return Some(self.slots.len() + oi);
                }
            }
        }
        None
    }

    #[inline]
    fn find_slot_index<'a, S: TermSource<'a>>(
        &self,
        src: S,
        key: RawWord,
        key_hash: u64,
        atoms: Option<&AtomTable>,
    ) -> Option<usize> {
        if src.ptr_tag(key).is_none() {
            return self.find_immediate_slot(key, key_hash);
        }
        let mask = self.slots.len().wrapping_sub(1);
        if mask == usize::MAX {
            return None;
        }
        let mut idx = ((key_hash >> 4) as usize) & mask;
        for _ in 0..self.slots.len() {
            match self.slots.get(idx)? {
                BagSlot::Occupied(e)
                    if e.inline_key.is_non_value()
                        && e.key_hash == key_hash
                        && e.rows.first().is_some_and(|r| {
                            term_eq_exact_cross(r, e.key_word, src, key, atoms)
                        }) =>
                {
                    return Some(idx);
                }
                BagSlot::Occupied(_) | BagSlot::Tombstone | BagSlot::FixedTombstone(_) => {
                    idx = (idx + 1) & mask;
                }
                BagSlot::Empty => break,
            }
        }
        if !self.fixed_overflow.is_empty() {
            for (oi, slot) in self.fixed_overflow.iter().enumerate() {
                if let BagSlot::Occupied(e) = slot
                    && e.inline_key.is_non_value()
                    && e.key_hash == key_hash
                    && e.rows
                        .first()
                        .is_some_and(|r| term_eq_exact_cross(r, e.key_word, src, key, atoms))
                {
                    return Some(self.slots.len() + oi);
                }
            }
        }
        None
    }

    #[inline]
    fn find_slot_or_fixed_tombstone_index<'a, S: TermSource<'a>>(
        &self,
        src: S,
        key: RawWord,
        key_hash: u64,
        atoms: Option<&AtomTable>,
    ) -> Option<usize> {
        let is_imm = src.ptr_tag(key).is_none();
        let mask = self.slots.len().wrapping_sub(1);
        if mask == usize::MAX {
            return None;
        }
        let mut idx = ((key_hash >> 4) as usize) & mask;
        for _ in 0..self.slots.len() {
            match self.slots.get(idx)? {
                BagSlot::Occupied(e)
                    if if is_imm {
                        e.inline_key == key
                    } else {
                        e.inline_key.is_non_value()
                            && e.key_hash == key_hash
                            && e.rows.first().is_some_and(|r| {
                                term_eq_exact_cross(r, e.key_word, src, key, atoms)
                            })
                    } =>
                {
                    return Some(idx);
                }
                BagSlot::FixedTombstone(ft)
                    if if is_imm {
                        ft.matches_immediate(key)
                    } else {
                        ft.matches_source(src, key, key_hash, atoms)
                    } =>
                {
                    return Some(idx);
                }
                BagSlot::Occupied(_) | BagSlot::Tombstone | BagSlot::FixedTombstone(_) => {
                    idx = (idx + 1) & mask;
                }
                BagSlot::Empty => break,
            }
        }
        if !self.fixed_overflow.is_empty() {
            for (oi, slot) in self.fixed_overflow.iter().enumerate() {
                match slot {
                    BagSlot::Occupied(e)
                        if if is_imm {
                            e.inline_key == key
                        } else {
                            e.inline_key.is_non_value()
                                && e.key_hash == key_hash
                                && e.rows.first().is_some_and(|r| {
                                    term_eq_exact_cross(r, e.key_word, src, key, atoms)
                                })
                        } =>
                    {
                        return Some(self.slots.len() + oi);
                    }
                    BagSlot::FixedTombstone(ft)
                        if if is_imm {
                            ft.matches_immediate(key)
                        } else {
                            ft.matches_source(src, key, key_hash, atoms)
                        } =>
                    {
                        return Some(self.slots.len() + oi);
                    }
                    _ => {}
                }
            }
        }
        None
    }

    fn rehash(&mut self, next_cap: usize) {
        cold_path();
        let prev = core::mem::replace(&mut self.slots, alloc_empty_bag_slots(next_cap));
        let prev_overflow =
            core::mem::replace(&mut self.fixed_overflow, Vec::new_in(OriginAlloc::new()));
        self.key_count = 0;
        self.overflow_key_count = 0;
        self.tombstones = 0;
        self.row_count = 0;
        self.word_count = 0;
        for slot in prev.into_vec().into_iter().chain(prev_overflow) {
            if let BagSlot::Occupied(entry) = slot {
                self.insert_bucket_no_grow(entry);
            }
        }
    }

    fn grow_or_rehash(&mut self) {
        let min_cap = (self.key_count.saturating_add(1) * 2)
            .next_power_of_two()
            .max(16);
        let next_cap = if (self.key_count + 1) * 4 <= self.slots.len() {
            self.slots.len().max(min_cap)
        } else {
            (self.slots.len() * 2).max(min_cap)
        };
        self.rehash(next_cap);
    }

    fn unfix_cleanup(&mut self) {
        let has_fixed_tombstones = self
            .slots
            .iter()
            .any(|s| matches!(s, BagSlot::FixedTombstone(_)));
        let needs_rehash = has_fixed_tombstones
            || !self.fixed_overflow.is_empty()
            || (self.key_count + self.tombstones + 1) * 2 > self.slots.len();
        if needs_rehash {
            let min_cap = (self.key_count.saturating_add(1) * 2)
                .next_power_of_two()
                .max(16);
            let next_cap = self.slots.len().max(min_cap);
            self.rehash(next_cap);
        }
    }

    fn insert_bucket_no_grow(&mut self, entry: BagEntry) {
        debug_assert!(self.key_count + self.tombstones < self.slots.len());
        let mask = self.slots.len() - 1;
        let mut idx = ((entry.key_hash >> 4) as usize) & mask;
        let words: usize = entry.rows.iter().map(|r| r.words.len()).sum();
        loop {
            match &mut self.slots[idx] {
                BagSlot::Empty => {
                    self.row_count += entry.rows.len();
                    self.word_count += words;
                    self.slots[idx] = BagSlot::Occupied(entry);
                    self.key_count += 1;
                    return;
                }
                BagSlot::Occupied(_) | BagSlot::Tombstone | BagSlot::FixedTombstone(_) => {
                    idx = (idx + 1) & mask;
                }
            }
        }
    }

    fn insert_row(
        &mut self,
        key_hash: u64,
        key_word: RawWord,
        row: DetachedRow,
        dedup_rows: bool,
        atoms: Option<&AtomTable>,
        fixed: bool,
    ) -> (i64, i64, Option<DetachedRow>) {
        let mask = self.slots.len() - 1;
        let mut idx = ((key_hash >> 4) as usize) & mask;
        let mut first_plain_tombstone: Option<usize> = None;
        let mut matching_fixed_tombstone: Option<usize> = None;
        let inline_key = inline_key_of(key_word);
        let is_imm = !inline_key.is_non_value();
        let new_words = row.words.len();
        let mut empty_idx: Option<usize> = None;
        for _ in 0..self.slots.len() {
            match &mut self.slots[idx] {
                BagSlot::Occupied(cur)
                    if if is_imm {
                        cur.inline_key == inline_key
                    } else {
                        cur.inline_key.is_non_value()
                            && cur.key_hash == key_hash
                            && cur.rows.first().is_some_and(|r| {
                                term_eq_exact_cross(r, cur.key_word, &row, key_word, atoms)
                            })
                    } =>
                {
                    if dedup_rows
                        && cur.rows.iter().any(|existing| {
                            term_eq_exact_cross(existing, existing.root, &row, row.root, atoms)
                        })
                    {
                        return (0, 0, Some(row));
                    }
                    cur.rows.push(row);
                    self.row_count += 1;
                    self.word_count += new_words;
                    return (1, new_words as i64, None);
                }
                BagSlot::Occupied(_) => idx = (idx + 1) & mask,
                BagSlot::Tombstone => {
                    if first_plain_tombstone.is_none() {
                        first_plain_tombstone = Some(idx);
                    }
                    idx = (idx + 1) & mask;
                }
                BagSlot::FixedTombstone(ft) => {
                    if matching_fixed_tombstone.is_none()
                        && if is_imm {
                            ft.matches_immediate(inline_key)
                        } else {
                            ft.matches_source(&row, key_word, key_hash, atoms)
                        }
                    {
                        matching_fixed_tombstone = Some(idx);
                    } else if !fixed && first_plain_tombstone.is_none() {
                        first_plain_tombstone = Some(idx);
                    }
                    idx = (idx + 1) & mask;
                }
                BagSlot::Empty => {
                    empty_idx = Some(idx);
                    break;
                }
            }
        }

        if !self.fixed_overflow.is_empty() {
            let mut overflow_fixed_tombstone: Option<usize> = None;
            for (oi, slot) in self.fixed_overflow.iter_mut().enumerate() {
                match slot {
                    BagSlot::Occupied(cur)
                        if if is_imm {
                            cur.inline_key == inline_key
                        } else {
                            cur.inline_key.is_non_value()
                                && cur.key_hash == key_hash
                                && cur.rows.first().is_some_and(|r| {
                                    term_eq_exact_cross(r, cur.key_word, &row, key_word, atoms)
                                })
                        } =>
                    {
                        if dedup_rows
                            && cur.rows.iter().any(|existing| {
                                term_eq_exact_cross(existing, existing.root, &row, row.root, atoms)
                            })
                        {
                            return (0, 0, Some(row));
                        }
                        cur.rows.push(row);
                        self.row_count += 1;
                        self.word_count += new_words;
                        return (1, new_words as i64, None);
                    }
                    BagSlot::FixedTombstone(ft)
                        if overflow_fixed_tombstone.is_none()
                            && if is_imm {
                                ft.matches_immediate(inline_key)
                            } else {
                                ft.matches_source(&row, key_word, key_hash, atoms)
                            } =>
                    {
                        overflow_fixed_tombstone = Some(oi);
                    }
                    _ => {}
                }
            }
            if let Some(oi) = overflow_fixed_tombstone {
                let mut rows: Vec<DetachedRow, OriginAlloc<Ets>> =
                    Vec::with_capacity_in(1, OriginAlloc::new());
                rows.push(row);
                self.fixed_overflow[oi] = BagSlot::Occupied(BagEntry {
                    key_hash,
                    inline_key,
                    key_word,
                    rows,
                });
                self.key_count += 1;
                self.overflow_key_count += 1;
                self.row_count += 1;
                self.word_count += new_words;
                return (1, new_words as i64, None);
            }
        }

        let mut rows: Vec<DetachedRow, OriginAlloc<Ets>> =
            Vec::with_capacity_in(1, OriginAlloc::new());
        rows.push(row);
        let entry = BagEntry {
            key_hash,
            inline_key,
            key_word,
            rows,
        };
        if !fixed && (self.key_count + self.tombstones + 1) * 2 > self.slots.len() {
            self.grow_or_rehash();
            self.insert_bucket_no_grow(entry);
            return (1, new_words as i64, None);
        }
        if let Some(target) = matching_fixed_tombstone.or(first_plain_tombstone) {
            self.tombstones -= 1;
            self.slots[target] = BagSlot::Occupied(entry);
            self.key_count += 1;
            self.row_count += 1;
            self.word_count += new_words;
            return (1, new_words as i64, None);
        }
        let slots_keys = self.key_count - self.overflow_key_count;
        if let Some(target) = empty_idx
            && slots_keys + self.tombstones + 1 < self.slots.len()
        {
            self.slots[target] = BagSlot::Occupied(entry);
            self.key_count += 1;
            self.row_count += 1;
            self.word_count += new_words;
            return (1, new_words as i64, None);
        }
        debug_assert!(
            fixed,
            "unfixed BagShard should have grown before filling slots"
        );
        self.fixed_overflow.push(BagSlot::Occupied(entry));
        self.key_count += 1;
        self.overflow_key_count += 1;
        self.row_count += 1;
        self.word_count += new_words;
        (1, new_words as i64, None)
    }

    fn retain_rows_at(
        &mut self,
        idx: usize,
        keypos: usize,
        fixed: bool,
        mut keep: impl FnMut(&DetachedRow) -> bool,
        retired: &mut Vec<DetachedRow>,
    ) -> (usize, usize) {
        let in_overflow = idx >= self.slots.len();
        let Some(BagSlot::Occupied(entry)) = self.slot_at_mut(idx) else {
            return (0, 0);
        };
        let before = entry.rows.len();
        let mut kept = 0;
        let mut removed_words = 0;
        for i in 0..before {
            if keep(&entry.rows[i]) {
                if i != kept {
                    entry.rows.swap(i, kept);
                }
                kept += 1;
            } else {
                removed_words += entry.rows[i].words.len();
            }
        }
        let removed = before - kept;
        if removed == 0 {
            return (0, 0);
        }
        let fixed_tomb = if kept == 0 && fixed {
            entry.rows.first().map(|first| {
                FixedTombstoneKey::from_entry(
                    entry.key_hash,
                    entry.inline_key,
                    entry.key_word,
                    first,
                )
            })
        } else {
            None
        };
        while entry.rows.len() > kept {
            retired.push(entry.rows.pop().expect("selected row"));
        }
        if let Some(first) = entry.rows.first() {
            // The representative coordinate is relative to the first row's slab.
            entry.key_word = first
                .root_tuple_element_1based(keypos)
                .expect("validated bag key");
        } else {
            if let Some(slot) = self.slot_at_mut(idx) {
                *slot = match fixed_tomb {
                    Some(ft) => BagSlot::FixedTombstone(ft),
                    None => BagSlot::Tombstone,
                };
            }
            self.key_count -= 1;
            if in_overflow {
                self.overflow_key_count -= 1;
            } else {
                self.tombstones += 1;
            }
        }
        self.row_count -= removed;
        self.word_count -= removed_words;
        (removed, removed_words)
    }

    fn remove_bucket_at(
        &mut self,
        idx: usize,
        fixed: bool,
    ) -> Option<(Vec<DetachedRow, OriginAlloc<Ets>>, usize)> {
        let in_overflow = idx >= self.slots.len();
        let slot = self.slot_at_mut(idx)?;
        let prev = core::mem::replace(slot, BagSlot::Tombstone);
        if let BagSlot::Occupied(entry) = prev {
            if fixed && let Some(first) = entry.rows.first() {
                let ft = FixedTombstoneKey::from_entry(
                    entry.key_hash,
                    entry.inline_key,
                    entry.key_word,
                    first,
                );
                *slot = BagSlot::FixedTombstone(ft);
            }
            let words: usize = entry.rows.iter().map(|r| r.words.len()).sum();
            self.key_count -= 1;
            if in_overflow {
                self.overflow_key_count -= 1;
            } else {
                self.tombstones += 1;
            }
            self.row_count -= entry.rows.len();
            self.word_count -= words;
            Some((entry.rows, words))
        } else {
            *slot = prev;
            None
        }
    }
}

struct OrderedEntry {
    key_word: RawWord,
    row: DetachedRow,
}

const BTREE_B: usize = 16;
const BTREE_MIN_KEYS: usize = BTREE_B - 1;
const BTREE_MAX_KEYS: usize = 2 * BTREE_B - 1;
// With at least two children at the root and 16 at each non-root branch,
// a seventeenth level would require more rows than a usize can count.
const BTREE_MAX_DEPTH: usize = 16;

struct BTreeNode {
    entries: Vec<OrderedEntry, OriginAlloc<Ets>>,
    children: Vec<BTreeNode, OriginAlloc<Ets>>,
    subtree_len: usize,
}

enum InsertOutcome {
    Replaced(OrderedEntry),
    Inserted,
    Split(OrderedEntry, BTreeNode),
}

impl BTreeNode {
    fn new_leaf() -> Self {
        Self {
            entries: Vec::new_in(OriginAlloc::new()),
            children: Vec::new_in(OriginAlloc::new()),
            subtree_len: 0,
        }
    }

    #[inline(always)]
    fn is_leaf(&self) -> bool {
        self.children.is_empty()
    }

    #[inline]
    fn search_entries(
        &self,
        cmp: &mut (impl FnMut(&OrderedEntry) -> Ordering + ?Sized),
    ) -> Result<usize, usize> {
        let mut lo = 0usize;
        let mut hi = self.entries.len();
        while lo < hi {
            let mid = lo + ((hi - lo) >> 1);
            match cmp(&self.entries[mid]) {
                Ordering::Less => hi = mid,
                Ordering::Greater => lo = mid + 1,
                Ordering::Equal => return Ok(mid),
            }
        }
        Err(lo)
    }

    #[inline]
    fn first_entry(&self) -> &OrderedEntry {
        let mut cur = self;
        while !cur.is_leaf() {
            cur = &cur.children[0];
        }
        &cur.entries[0]
    }

    #[inline]
    fn last_entry(&self) -> &OrderedEntry {
        let mut cur = self;
        while !cur.is_leaf() {
            cur = &cur.children[cur.children.len() - 1];
        }
        &cur.entries[cur.entries.len() - 1]
    }

    fn recompute_len(&mut self) {
        let child_sum: usize = self.children.iter().map(|c| c.subtree_len).sum();
        self.subtree_len = self.entries.len() + child_sum;
    }

    fn split(&mut self) -> (OrderedEntry, Self) {
        debug_assert_eq!(self.entries.len(), BTREE_MAX_KEYS + 1);
        debug_assert!(self.is_leaf() || self.children.len() == self.entries.len() + 1);
        let mid = self.entries.len() / 2;
        let right_entries = self.entries.split_off(mid);
        let median = self.entries.pop().expect("split node has median");
        let right_children = if self.is_leaf() {
            Vec::new_in(OriginAlloc::new())
        } else {
            self.children.split_off(mid)
        };
        let mut right = Self {
            entries: right_entries,
            children: right_children,
            subtree_len: 0,
        };
        self.recompute_len();
        right.recompute_len();
        (median, right)
    }

    fn insert_rec(
        &mut self,
        entry: OrderedEntry,
        cmp: &dyn Fn(&OrderedEntry, &OrderedEntry) -> Ordering,
    ) -> InsertOutcome {
        match self.search_entries(&mut |existing| cmp(&entry, existing)) {
            Ok(i) => InsertOutcome::Replaced(core::mem::replace(&mut self.entries[i], entry)),
            Err(i) => {
                if self.is_leaf() {
                    self.entries.insert(i, entry);
                    self.subtree_len += 1;
                    if self.entries.len() <= BTREE_MAX_KEYS {
                        InsertOutcome::Inserted
                    } else {
                        let (median, right) = self.split();
                        InsertOutcome::Split(median, right)
                    }
                } else {
                    match self.children[i].insert_rec(entry, cmp) {
                        outcome @ InsertOutcome::Replaced(_) => outcome,
                        InsertOutcome::Inserted => {
                            self.subtree_len += 1;
                            InsertOutcome::Inserted
                        }
                        InsertOutcome::Split(median, right) => {
                            self.entries.insert(i, median);
                            self.children.insert(i + 1, right);
                            self.subtree_len += 1;
                            if self.entries.len() <= BTREE_MAX_KEYS {
                                InsertOutcome::Inserted
                            } else {
                                let (up_med, up_right) = self.split();
                                InsertOutcome::Split(up_med, up_right)
                            }
                        }
                    }
                }
            }
        }
    }

    fn remove_max(&mut self) -> OrderedEntry {
        if self.is_leaf() {
            self.subtree_len -= 1;
            self.entries.pop().expect("non-empty leaf")
        } else {
            let last = self.children.len() - 1;
            let res = self.children[last].remove_max();
            self.subtree_len -= 1;
            self.rebalance_child(last);
            res
        }
    }

    fn rebalance_child(&mut self, idx: usize) {
        if self.children[idx].entries.len() >= BTREE_MIN_KEYS {
            return;
        }
        // Borrow from left sibling if it has spare keys.
        if idx > 0 && self.children[idx - 1].entries.len() > BTREE_MIN_KEYS {
            let borrowed_entry = self.children[idx - 1]
                .entries
                .pop()
                .expect("left sibling has spare entry");
            let borrowed_child = if self.children[idx - 1].is_leaf() {
                None
            } else {
                Some(
                    self.children[idx - 1]
                        .children
                        .pop()
                        .expect("internal left sibling has child"),
                )
            };
            let moved_child_len = borrowed_child.as_ref().map_or(0, |c| c.subtree_len);
            self.children[idx - 1].subtree_len -= 1 + moved_child_len;
            let sep = core::mem::replace(&mut self.entries[idx - 1], borrowed_entry);
            self.children[idx].entries.insert(0, sep);
            if let Some(c) = borrowed_child {
                self.children[idx].children.insert(0, c);
            }
            self.children[idx].subtree_len += 1 + moved_child_len;
            return;
        }
        // Borrow from right sibling if it has spare keys.
        if idx + 1 < self.children.len() && self.children[idx + 1].entries.len() > BTREE_MIN_KEYS {
            let borrowed_entry = self.children[idx + 1].entries.remove(0);
            let borrowed_child = if self.children[idx + 1].is_leaf() {
                None
            } else {
                Some(self.children[idx + 1].children.remove(0))
            };
            let moved_child_len = borrowed_child.as_ref().map_or(0, |c| c.subtree_len);
            self.children[idx + 1].subtree_len -= 1 + moved_child_len;
            let sep = core::mem::replace(&mut self.entries[idx], borrowed_entry);
            self.children[idx].entries.push(sep);
            if let Some(c) = borrowed_child {
                self.children[idx].children.push(c);
            }
            self.children[idx].subtree_len += 1 + moved_child_len;
            return;
        }
        // Merge with an adjacent sibling.
        let left_idx = if idx > 0 { idx - 1 } else { 0 };
        let sep = self.entries.remove(left_idx);
        let right = self.children.remove(left_idx + 1);
        let left = &mut self.children[left_idx];
        left.entries.push(sep);
        left.entries.extend(right.entries);
        left.children.extend(right.children);
        left.subtree_len += 1 + right.subtree_len;
    }

    fn remove_separator(&mut self, idx: usize) -> OrderedEntry {
        let predecessor = self.children[idx].remove_max();
        let removed = core::mem::replace(&mut self.entries[idx], predecessor);
        self.subtree_len -= 1;
        self.rebalance_child(idx);
        removed
    }

    fn remove_rec(
        &mut self,
        cmp: &mut (impl FnMut(&OrderedEntry) -> Ordering + ?Sized),
        pred: &mut impl FnMut(&OrderedEntry) -> bool,
    ) -> Option<OrderedEntry> {
        match self.search_entries(cmp) {
            Ok(i) => {
                if !pred(&self.entries[i]) {
                    return None;
                }
                if self.is_leaf() {
                    self.subtree_len -= 1;
                    Some(self.entries.remove(i))
                } else {
                    Some(self.remove_separator(i))
                }
            }
            Err(i) => {
                if self.is_leaf() {
                    return None;
                }
                let removed = self.children[i].remove_rec(cmp, pred)?;
                self.subtree_len -= 1;
                self.rebalance_child(i);
                Some(removed)
            }
        }
    }

    fn remove_by_rank_rec(&mut self, mut rank: usize) -> OrderedEntry {
        if self.is_leaf() {
            self.subtree_len -= 1;
            return self.entries.remove(rank);
        }
        for i in 0..self.entries.len() {
            let left_len = self.children[i].subtree_len;
            if rank < left_len {
                let removed = self.children[i].remove_by_rank_rec(rank);
                self.subtree_len -= 1;
                self.rebalance_child(i);
                return removed;
            }
            if rank == left_len {
                return self.remove_separator(i);
            }
            rank -= left_len + 1;
        }
        let last = self.children.len() - 1;
        let removed = self.children[last].remove_by_rank_rec(rank);
        self.subtree_len -= 1;
        self.rebalance_child(last);
        removed
    }
}

struct BTreeCursor<'a> {
    frames: [Option<(&'a BTreeNode, usize)>; BTREE_MAX_DEPTH],
    depth: usize,
}

impl<'a> BTreeCursor<'a> {
    #[inline]
    const fn empty() -> Self {
        Self {
            frames: [None; BTREE_MAX_DEPTH],
            depth: 0,
        }
    }

    #[inline]
    fn push(&mut self, node: &'a BTreeNode, idx: usize) {
        self.frames[self.depth] = Some((node, idx));
        self.depth += 1;
    }

    #[inline]
    fn pop(&mut self) -> Option<(&'a BTreeNode, usize)> {
        if self.depth == 0 {
            return None;
        }
        self.depth -= 1;
        self.frames[self.depth].take()
    }

    fn push_left_spine(&mut self, mut cur: &'a BTreeNode) {
        loop {
            self.push(cur, 0);
            if cur.is_leaf() {
                break;
            }
            cur = &cur.children[0];
        }
    }

    fn push_right_spine(&mut self, mut cur: &'a BTreeNode) {
        loop {
            self.push(cur, cur.entries.len() - 1);
            if cur.is_leaf() {
                break;
            }
            cur = &cur.children[cur.children.len() - 1];
        }
    }

    fn seek_first(root: Option<&'a BTreeNode>) -> Self {
        let mut cursor = Self::empty();
        if let Some(node) = root {
            cursor.push_left_spine(node);
        }
        cursor
    }

    fn seek_last(root: Option<&'a BTreeNode>) -> Self {
        let mut cursor = Self::empty();
        if let Some(node) = root {
            cursor.push_right_spine(node);
        }
        cursor
    }

    fn seek_after(
        root: Option<&'a BTreeNode>,
        cmp: &mut (impl FnMut(&OrderedEntry) -> Ordering + ?Sized),
    ) -> Self {
        let mut cursor = Self::empty();
        let Some(mut cur) = root else {
            return cursor;
        };
        loop {
            match cur.search_entries(cmp) {
                Ok(i) => {
                    if i + 1 < cur.entries.len() {
                        cursor.push(cur, i + 1);
                    }
                    if !cur.is_leaf() {
                        cursor.push_left_spine(&cur.children[i + 1]);
                    }
                    break;
                }
                Err(i) => {
                    if i < cur.entries.len() {
                        cursor.push(cur, i);
                    }
                    if cur.is_leaf() {
                        break;
                    }
                    cur = &cur.children[i];
                }
            }
        }
        cursor
    }

    fn seek_before(
        root: Option<&'a BTreeNode>,
        cmp: &mut (impl FnMut(&OrderedEntry) -> Ordering + ?Sized),
    ) -> Self {
        let mut cursor = Self::empty();
        let Some(mut cur) = root else {
            return cursor;
        };
        loop {
            match cur.search_entries(cmp) {
                Ok(i) => {
                    if i > 0 {
                        cursor.push(cur, i - 1);
                    }
                    if !cur.is_leaf() {
                        cursor.push_right_spine(&cur.children[i]);
                    }
                    break;
                }
                Err(i) => {
                    if i > 0 {
                        cursor.push(cur, i - 1);
                    }
                    if cur.is_leaf() {
                        break;
                    }
                    cur = &cur.children[i];
                }
            }
        }
        cursor
    }

    fn seek_partly_bound_forward(
        root: Option<&'a BTreeNode>,
        cmp: &mut (impl FnMut(&OrderedEntry) -> Ordering + ?Sized),
    ) -> Self {
        let mut cursor = Self::empty();
        let Some(mut cur) = root else {
            return cursor;
        };
        loop {
            let mut lo = 0usize;
            let mut hi = cur.entries.len();
            while lo < hi {
                let mid = lo + ((hi - lo) >> 1);
                if cmp(&cur.entries[mid]) == Ordering::Greater {
                    lo = mid + 1;
                } else {
                    hi = mid;
                }
            }
            if lo < cur.entries.len() {
                cursor.push(cur, lo);
            }
            if cur.is_leaf() {
                break;
            }
            cur = &cur.children[lo];
        }
        cursor
    }

    fn seek_partly_bound_backward(
        root: Option<&'a BTreeNode>,
        cmp: &mut impl FnMut(&OrderedEntry) -> Ordering,
    ) -> Self {
        let mut cursor = Self::empty();
        let Some(mut cur) = root else {
            return cursor;
        };
        loop {
            let mut lo = 0usize;
            let mut hi = cur.entries.len();
            while lo < hi {
                let mid = lo + ((hi - lo) >> 1);
                if cmp(&cur.entries[mid]) != Ordering::Less {
                    lo = mid + 1;
                } else {
                    hi = mid;
                }
            }
            if lo > 0 {
                cursor.push(cur, lo - 1);
            }
            if cur.is_leaf() {
                break;
            }
            cur = &cur.children[lo];
        }
        cursor
    }

    #[inline]
    fn next_forward(&mut self) -> Option<&'a OrderedEntry> {
        let (node, idx) = self.pop()?;
        let entry = &node.entries[idx];
        if idx + 1 < node.entries.len() {
            self.push(node, idx + 1);
        }
        if !node.is_leaf() {
            self.push_left_spine(&node.children[idx + 1]);
        }
        Some(entry)
    }

    #[inline]
    fn next_backward(&mut self) -> Option<&'a OrderedEntry> {
        let (node, idx) = self.pop()?;
        let entry = &node.entries[idx];
        if idx > 0 {
            self.push(node, idx - 1);
        }
        if !node.is_leaf() {
            self.push_right_spine(&node.children[idx]);
        }
        Some(entry)
    }

    #[inline]
    fn next(&mut self, forward: bool) -> Option<&'a OrderedEntry> {
        if forward {
            self.next_forward()
        } else {
            self.next_backward()
        }
    }
}

/// Safe-Rust order-statistic B-tree backing `ordered_set` tables under `OriginAlloc<Ets>`.
///
/// Keys follow BEAM arithmetic term order. A seek visits `O(log N)` nodes
/// using a fixed cursor stack. Comparisons may use the atom table's read guard
/// and allocate scratch space for compound keys.
struct OrderedSetStore {
    root: Option<BTreeNode>,
    word_count: usize,
}

#[inline]
fn term_cmp_arith_opt<'a, 'b, SA: TermSource<'a>, SB: TermSource<'b>>(
    sa: SA,
    a: RawWord,
    sb: SB,
    b: RawWord,
    atoms: Option<&AtomTable>,
) -> Ordering {
    if ((a.0 | b.0) & TAG_MASK) == 0 {
        return (a.0 as i64).cmp(&(b.0 as i64));
    }
    // Both sources use the same immediate identity namespace. Equal pointer
    // coordinates can name different values in different sources.
    if a.0 == b.0 && sa.ptr_tag(a).is_none() && sb.ptr_tag(b).is_none() {
        return Ordering::Equal;
    }
    match atoms {
        Some(tbl) => tbl.with_read_slice(|slice| {
            let resolver = |id: u32| slice.get(id as usize).map(String::as_str).unwrap_or("");
            term_cmp_cross(sa, a, sb, b, false, Some(&resolver), Some(tbl))
        }),
        None => term_cmp_cross(sa, a, sb, b, false, None, None),
    }
}

impl OrderedSetStore {
    fn new() -> Self {
        Self {
            root: None,
            word_count: 0,
        }
    }

    #[inline]
    fn len(&self) -> usize {
        self.root.as_ref().map_or(0, |r| r.subtree_len)
    }

    #[inline]
    fn with_key_cmp<'a, S: TermSource<'a>, R>(
        src: S,
        key: RawWord,
        atoms: Option<&AtomTable>,
        f: impl FnOnce(&mut dyn FnMut(&OrderedEntry) -> Ordering) -> R,
    ) -> R {
        if (key.0 & TAG_MASK) == 0 {
            let k_i = key.0 as i64;
            let mut cmp = |entry: &OrderedEntry| {
                if (entry.key_word.0 & TAG_MASK) == 0 {
                    return k_i.cmp(&(entry.key_word.0 as i64));
                }
                term_cmp_arith_opt(src, key, &entry.row, entry.key_word, atoms)
            };
            return f(&mut cmp);
        }
        let mut cmp =
            |entry: &OrderedEntry| term_cmp_arith_opt(src, key, &entry.row, entry.key_word, atoms);
        f(&mut cmp)
    }

    #[inline]
    fn with_entry_cmp<R>(
        atoms: Option<&AtomTable>,
        f: impl FnOnce(&dyn Fn(&OrderedEntry, &OrderedEntry) -> Ordering) -> R,
    ) -> R {
        let cmp = |a: &OrderedEntry, b: &OrderedEntry| {
            term_cmp_arith_opt(&a.row, a.key_word, &b.row, b.key_word, atoms)
        };
        f(&cmp)
    }

    fn get<'a, S: TermSource<'a>>(
        &self,
        src: S,
        key: RawWord,
        atoms: Option<&AtomTable>,
    ) -> Option<&OrderedEntry> {
        let mut cur = self.root.as_ref()?;
        Self::with_key_cmp(src, key, atoms, |cmp| {
            loop {
                match cur.search_entries(cmp) {
                    Ok(i) => return Some(&cur.entries[i]),
                    Err(i) => {
                        if cur.is_leaf() {
                            return None;
                        }
                        cur = &cur.children[i];
                    }
                }
            }
        })
    }

    fn get_mut<'a, S: TermSource<'a>>(
        &mut self,
        src: S,
        key: RawWord,
        atoms: Option<&AtomTable>,
    ) -> Option<&mut OrderedEntry> {
        let mut cur = self.root.as_mut()?;
        Self::with_key_cmp(src, key, atoms, move |cmp| {
            loop {
                match cur.search_entries(cmp) {
                    Ok(i) => return Some(&mut cur.entries[i]),
                    Err(i) => {
                        if cur.is_leaf() {
                            return None;
                        }
                        cur = &mut cur.children[i];
                    }
                }
            }
        })
    }

    fn insert_delta(
        &mut self,
        entry: OrderedEntry,
        atoms: Option<&AtomTable>,
    ) -> (bool, i64, Option<DetachedRow>) {
        let new_words = entry.row.words.len();
        let Some(root) = self.root.as_mut() else {
            let mut leaf = BTreeNode::new_leaf();
            leaf.entries.push(entry);
            leaf.subtree_len = 1;
            self.root = Some(leaf);
            self.word_count = new_words;
            return (true, new_words as i64, None);
        };
        let outcome = Self::with_entry_cmp(atoms, |cmp| root.insert_rec(entry, cmp));
        match outcome {
            InsertOutcome::Replaced(old) => {
                let delta = new_words as i64 - old.row.words.len() as i64;
                self.word_count = (self.word_count as isize + delta as isize) as usize;
                (false, delta, Some(old.row))
            }
            InsertOutcome::Inserted => {
                self.word_count += new_words;
                (true, new_words as i64, None)
            }
            InsertOutcome::Split(median, right) => {
                let old_root = self.root.take().expect("root existed");
                let mut new_root = BTreeNode::new_leaf();
                new_root.subtree_len = old_root.subtree_len + right.subtree_len + 1;
                new_root.entries.push(median);
                new_root.children.push(old_root);
                new_root.children.push(right);
                self.root = Some(new_root);
                self.word_count += new_words;
                (true, new_words as i64, None)
            }
        }
    }

    fn upsert_flat_immediate_tuple(
        &mut self,
        heap: &HeapMut<'_>,
        key_word: RawWord,
        obj: &[RawWord],
        atoms: Option<&AtomTable>,
    ) -> (i64, i64, Option<DetachedRow>) {
        if let Some(existing) = self.get_mut(heap, key_word, atoms) {
            let old_words = existing.row.words.len();
            let retired = existing.row.overwrite_with_flat_immediate_tuple(obj);
            let new_words = existing.row.words.len();
            existing.key_word = key_word;
            self.word_count = self.word_count + new_words - old_words;
            (0, new_words as i64 - old_words as i64, retired)
        } else {
            let row = DetachedRow::from_flat_immediate_tuple(obj, SPACE_DETACHED);
            let (inserted, words, retired) =
                self.insert_delta(OrderedEntry { key_word, row }, atoms);
            (i64::from(inserted), words, retired)
        }
    }

    fn remove_if<'a, S: TermSource<'a>>(
        &mut self,
        src: S,
        key: RawWord,
        atoms: Option<&AtomTable>,
        mut pred: impl FnMut(&OrderedEntry) -> bool,
    ) -> Option<OrderedEntry> {
        let root = self.root.as_mut()?;
        let removed = Self::with_key_cmp(src, key, atoms, |cmp| root.remove_rec(cmp, &mut pred))?;
        self.word_count -= removed.row.words.len();
        self.collapse_empty_root();
        Some(removed)
    }

    fn remove<'a, S: TermSource<'a>>(
        &mut self,
        src: S,
        key: RawWord,
        atoms: Option<&AtomTable>,
    ) -> Option<OrderedEntry> {
        self.remove_if(src, key, atoms, |_| true)
    }

    fn remove_matching(
        &mut self,
        mut matches: impl FnMut(&DetachedRow) -> bool,
        retired_rows: &mut Vec<DetachedRow>,
        retired_stores: &mut Vec<Self>,
    ) -> (usize, usize) {
        let mut ranks = Vec::new();
        let mut cursor = self.cursor_first();
        let mut rank = 0;
        while let Some(entry) = cursor.next_forward() {
            if matches(&entry.row) {
                ranks.push(rank);
            }
            rank += 1;
        }
        let count = ranks.len();
        if count == 0 {
            return (0, 0);
        }
        if count == self.len() {
            let words = self.word_count;
            retired_stores.push(core::mem::replace(self, Self::new()));
            return (count, words);
        }
        let mut words = 0;
        for rank in ranks.into_iter().rev() {
            let entry = self.remove_by_rank(rank).expect("selected row rank");
            words += entry.row.words.len();
            retired_rows.push(entry.row);
        }
        (count, words)
    }

    fn remove_by_rank(&mut self, rank: usize) -> Option<OrderedEntry> {
        let root = self.root.as_mut()?;
        if rank >= root.subtree_len {
            return None;
        }
        let removed = root.remove_by_rank_rec(rank);
        self.word_count -= removed.row.words.len();
        self.collapse_empty_root();
        Some(removed)
    }

    fn collapse_empty_root(&mut self) {
        if let Some(root) = self.root.as_mut()
            && root.entries.is_empty()
        {
            self.root = if root.children.is_empty() {
                None
            } else {
                Some(root.children.pop().expect("sole child"))
            };
        }
    }

    fn drain_sorted(&mut self) -> Vec<OrderedEntry, OriginAlloc<Ets>> {
        fn drain_node(node: BTreeNode, out: &mut Vec<OrderedEntry, OriginAlloc<Ets>>) {
            if node.children.is_empty() {
                out.extend(node.entries);
            } else {
                let mut children = node.children.into_iter();
                for entry in node.entries {
                    if let Some(c) = children.next() {
                        drain_node(c, out);
                    }
                    out.push(entry);
                }
                if let Some(last_c) = children.next() {
                    drain_node(last_c, out);
                }
            }
        }
        let mut out: Vec<OrderedEntry, OriginAlloc<Ets>> =
            Vec::with_capacity_in(self.len(), OriginAlloc::new());
        if let Some(root) = self.root.take() {
            drain_node(root, &mut out);
        }
        self.word_count = 0;
        out
    }

    fn from_sorted_vec(
        entries: Vec<OrderedEntry, OriginAlloc<Ets>>,
        atoms: Option<&AtomTable>,
    ) -> Self {
        // Adaptation stages rows in order, then rebuilds by normal insertion
        // while the affected bases are exclusively locked.
        let mut store = Self::new();
        for e in entries {
            let (inserted, _, _) = store.insert_delta(e, atoms);
            debug_assert!(inserted, "a rebuilt base contains unique keys");
        }
        store
    }

    fn first(&self) -> Option<&OrderedEntry> {
        Some(self.root.as_ref()?.first_entry())
    }

    fn last(&self) -> Option<&OrderedEntry> {
        Some(self.root.as_ref()?.last_entry())
    }

    fn next_entry<'a, S: TermSource<'a>>(
        &self,
        src: S,
        key: RawWord,
        atoms: Option<&AtomTable>,
    ) -> Option<&OrderedEntry> {
        let mut cur = self.root.as_ref()?;
        Self::with_key_cmp(src, key, atoms, |cmp| {
            let mut best: Option<&OrderedEntry> = None;
            loop {
                match cur.search_entries(cmp) {
                    Ok(i) => {
                        if !cur.is_leaf() {
                            return Some(cur.children[i + 1].first_entry());
                        }
                        return cur.entries.get(i + 1).or(best);
                    }
                    Err(i) => {
                        if let Some(e) = cur.entries.get(i) {
                            best = Some(e);
                        }
                        if cur.is_leaf() {
                            return best;
                        }
                        cur = &cur.children[i];
                    }
                }
            }
        })
    }

    fn prev_entry<'a, S: TermSource<'a>>(
        &self,
        src: S,
        key: RawWord,
        atoms: Option<&AtomTable>,
    ) -> Option<&OrderedEntry> {
        let mut cur = self.root.as_ref()?;
        Self::with_key_cmp(src, key, atoms, |cmp| {
            let mut best: Option<&OrderedEntry> = None;
            loop {
                match cur.search_entries(cmp) {
                    Ok(i) => {
                        if !cur.is_leaf() {
                            return Some(cur.children[i].last_entry());
                        }
                        return i.checked_sub(1).map(|p| &cur.entries[p]).or(best);
                    }
                    Err(i) => {
                        if i > 0 {
                            best = Some(&cur.entries[i - 1]);
                        }
                        if cur.is_leaf() {
                            return best;
                        }
                        cur = &cur.children[i];
                    }
                }
            }
        })
    }

    fn get_by_rank(&self, mut rank: usize) -> Option<&OrderedEntry> {
        let mut cur = self.root.as_ref()?;
        if rank >= cur.subtree_len {
            return None;
        }
        loop {
            if cur.is_leaf() {
                return cur.entries.get(rank);
            }
            for i in 0..cur.entries.len() {
                let left_len = cur.children[i].subtree_len;
                if rank < left_len {
                    cur = &cur.children[i];
                    break;
                }
                if rank == left_len {
                    return Some(&cur.entries[i]);
                }
                rank -= left_len + 1;
                if i + 1 == cur.entries.len() {
                    cur = &cur.children[i + 1];
                }
            }
        }
    }

    fn cursor_first(&self) -> BTreeCursor<'_> {
        BTreeCursor::seek_first(self.root.as_ref())
    }

    fn cursor_last(&self) -> BTreeCursor<'_> {
        BTreeCursor::seek_last(self.root.as_ref())
    }

    fn cursor_after<'a, S: TermSource<'a>>(
        &self,
        src: S,
        key: RawWord,
        atoms: Option<&AtomTable>,
        forward: bool,
    ) -> BTreeCursor<'_> {
        Self::with_key_cmp(src, key, atoms, |cmp| {
            if forward {
                BTreeCursor::seek_after(self.root.as_ref(), cmp)
            } else {
                BTreeCursor::seek_before(self.root.as_ref(), cmp)
            }
        })
    }

    fn cursor_across_pivot(
        &self,
        pivot: &CatreeRouteNode,
        atoms: Option<&AtomTable>,
        forward: bool,
    ) -> BTreeCursor<'_> {
        Self::with_key_cmp(&pivot.split_row, pivot.split_key_word, atoms, |cmp| {
            if forward {
                BTreeCursor::seek_partly_bound_forward(self.root.as_ref(), cmp)
            } else {
                BTreeCursor::seek_before(self.root.as_ref(), cmp)
            }
        })
    }

    fn cursor_partly_bound<'a, S: TermSource<'a>>(
        &self,
        src: S,
        pb: RawWord,
        atoms: Option<&AtomTable>,
        forward: bool,
    ) -> BTreeCursor<'_> {
        let Some(atoms) = atoms else {
            return if forward {
                self.cursor_first()
            } else {
                self.cursor_last()
            };
        };
        let mut cmp =
            |entry: &OrderedEntry| cmp_partly_bound(src, pb, &entry.row, entry.key_word, atoms);
        if forward {
            BTreeCursor::seek_partly_bound_forward(self.root.as_ref(), &mut cmp)
        } else {
            BTreeCursor::seek_partly_bound_backward(self.root.as_ref(), &mut cmp)
        }
    }
}

// ============================================================================
// Contention-Adapting `DbTableCATree` (`ordered_set` + `write_concurrency`)
// ============================================================================

const CATREE_MAX_ROUTE_HEIGHT: usize = 16;
const CATREE_CONTENDED_BUMP: i64 = 250;
const CATREE_UNCONTENDED_GRAVITY: i64 = -500;
const CATREE_SPLIT_THRESHOLD: i64 = 1_000;
const CATREE_JOIN_THRESHOLD: i64 = -1_000;
const CATREE_MIN_SPLIT_SIZE: usize = 64;
const CATREE_NUM_CHUNKS: usize = 10;
const CATREE_MAX_NODES: usize = 16 * ((1 << CATREE_NUM_CHUNKS) - 1);

struct CatreeRouteNode {
    split_row: DetachedRow,
    split_key_word: RawWord,
    split_inline_key: RawWord,
    left: AtomicU32,
    right: AtomicU32,
}

impl CatreeRouteNode {
    #[inline(always)]
    fn cmp_key<'a, S: TermSource<'a>>(
        &self,
        src: S,
        key: RawWord,
        atoms: Option<&AtomTable>,
    ) -> Ordering {
        if ((key.0 | self.split_inline_key.0) & TAG_MASK) == 0 {
            return (key.0 as i64).cmp(&(self.split_inline_key.0 as i64));
        }
        term_cmp_arith_opt(src, key, &self.split_row, self.split_key_word, atoms)
    }
}

struct CatreeBaseState {
    valid: bool,
    // Cumulative lock-acquisition feedback for this base.
    lock_stat: i64,
    store: OrderedSetStore,
}

struct CatreeBaseNode {
    lock: CacheAlignedRwLock<CatreeBaseState>,
}

enum CatreeNode {
    Route(CatreeRouteNode),
    Base(CatreeBaseNode),
}

struct RouteStep {
    base_id: u32,
    depth: usize,
    parent_route: Option<(u32, bool)>,
    grandparent_route: Option<(u32, bool)>,
    upper_route: Option<u32>,
    lower_route: Option<u32>,
}

type CatreeChunk = Box<[OnceLock<CatreeNode>], OriginAlloc<Ets>>;

struct CatreeTopology {
    root: AtomicU32,
    // IDs and copied pivots live until this topology is replaced. Split and
    // join stop publishing new nodes when the ID space is full.
    next_id: AtomicUsize,
    chunks: [OnceLock<CatreeChunk>; CATREE_NUM_CHUNKS],
    adapt_lock: Mutex<()>,
    debug_random_split_join: bool,
}

impl CatreeTopology {
    fn new(debug_random_split_join: bool) -> Self {
        let chunks = core::array::from_fn(|_| OnceLock::new());
        let tree = Self {
            root: AtomicU32::new(0),
            next_id: AtomicUsize::new(0),
            chunks,
            adapt_lock: Mutex::new(()),
            debug_random_split_join,
        };
        let root_id = tree.alloc_node(CatreeNode::Base(CatreeBaseNode {
            lock: CacheAlignedRwLock(RwLock::new(CatreeBaseState {
                valid: true,
                lock_stat: 0,
                store: OrderedSetStore::new(),
            })),
        }));
        tree.root.store(root_id, AtomicOrdering::Release);
        tree
    }

    #[inline(always)]
    fn chunk_coords(id: u32) -> Option<(usize, usize)> {
        let id_u = id as usize;
        if id_u >= CATREE_MAX_NODES {
            return None;
        }
        let shifted = id_u + 16;
        let chunk = (shifted.ilog2() as usize) - 4;
        let off = shifted - (16usize << chunk);
        Some((chunk, off))
    }

    // The initial root always fits. Adaptation checks capacity under adapt_lock.
    fn alloc_node(&self, node: CatreeNode) -> u32 {
        let id = self.next_id.fetch_add(1, AtomicOrdering::Relaxed);
        let (chunk_idx, off) =
            Self::chunk_coords(id as u32).expect("catree node capacity reserved");

        let slice = self.chunks[chunk_idx].get_or_init(|| {
            let cap = 16usize << chunk_idx;
            let mut vec: Vec<OnceLock<CatreeNode>, OriginAlloc<Ets>> =
                Vec::with_capacity_in(cap, OriginAlloc::new());
            vec.resize_with(cap, OnceLock::new);
            vec.into_boxed_slice()
        });
        assert!(
            slice[off].set(node).is_ok(),
            "each catree node ID is unique"
        );
        id as u32
    }

    #[inline(always)]
    fn node(&self, id: u32) -> &CatreeNode {
        let (chunk_idx, off) = Self::chunk_coords(id).expect("valid catree node id");
        self.chunks[chunk_idx]
            .get()
            .expect("initialized catree chunk")[off]
            .get()
            .expect("initialized catree node")
    }

    #[inline]
    fn route_to_base<'a, S: TermSource<'a>>(
        &self,
        src: S,
        key: RawWord,
        atoms: Option<&AtomTable>,
    ) -> (RouteStep, &CatreeBaseNode) {
        let mut cur = self.root.load(AtomicOrdering::Acquire);
        let mut depth = 0usize;
        let mut parent_route: Option<(u32, bool)> = None;
        let mut grandparent_route: Option<(u32, bool)> = None;
        let mut upper_route: Option<u32> = None;
        let mut lower_route: Option<u32> = None;
        loop {
            match self.node(cur) {
                CatreeNode::Route(r) => {
                    let go_left = r.cmp_key(src, key, atoms) == Ordering::Less;
                    grandparent_route = parent_route;
                    parent_route = Some((cur, go_left));
                    if go_left {
                        upper_route = Some(cur);
                        cur = r.left.load(AtomicOrdering::Acquire);
                    } else {
                        lower_route = Some(cur);
                        cur = r.right.load(AtomicOrdering::Acquire);
                    }
                    depth += 1;
                }
                CatreeNode::Base(b) => {
                    return (
                        RouteStep {
                            base_id: cur,
                            depth,
                            parent_route,
                            grandparent_route,
                            upper_route,
                            lower_route,
                        },
                        b,
                    );
                }
            }
        }
    }

    /// Routes to the leftmost (when `first`) or rightmost (when `!first`) base node.
    fn route_extreme(&self, first: bool) -> (RouteStep, &CatreeBaseNode) {
        let mut cur = self.root.load(AtomicOrdering::Acquire);
        let mut depth = 0usize;
        let mut parent_route: Option<(u32, bool)> = None;
        let mut grandparent_route: Option<(u32, bool)> = None;
        let mut upper_route: Option<u32> = None;
        let mut lower_route: Option<u32> = None;
        loop {
            match self.node(cur) {
                CatreeNode::Route(r) => {
                    grandparent_route = parent_route;
                    parent_route = Some((cur, first));
                    if first {
                        upper_route = Some(cur);
                        cur = r.left.load(AtomicOrdering::Acquire);
                    } else {
                        lower_route = Some(cur);
                        cur = r.right.load(AtomicOrdering::Acquire);
                    }
                    depth += 1;
                }
                CatreeNode::Base(b) => {
                    return (
                        RouteStep {
                            base_id: cur,
                            depth,
                            parent_route,
                            grandparent_route,
                            upper_route,
                            lower_route,
                        },
                        b,
                    );
                }
            }
        }
    }

    /// Routes to the base node immediately preceding `lower_route_id`'s split key (`keys < split_key`).
    fn route_strictly_before_route(
        &self,
        bound_route_id: u32,
        atoms: Option<&AtomTable>,
    ) -> (RouteStep, &CatreeBaseNode) {
        let CatreeNode::Route(bound_r) = self.node(bound_route_id) else {
            unreachable!()
        };
        let mut cur = self.root.load(AtomicOrdering::Acquire);
        let mut depth = 0usize;
        let mut parent_route: Option<(u32, bool)> = None;
        let mut grandparent_route: Option<(u32, bool)> = None;
        let mut upper_route: Option<u32> = None;
        let mut lower_route: Option<u32> = None;
        loop {
            match self.node(cur) {
                CatreeNode::Route(r) => {
                    // For keys strictly `< bound_r.split_key`: if `bound_r.split_key <= r.split_key`,
                    // all keys `< bound_r.split_key` are strictly `< r.split_key` (go left);
                    // otherwise keys just below `bound_r.split_key` lie `>= r.split_key` (go right)!
                    let cmp = r.cmp_key(&bound_r.split_row, bound_r.split_key_word, atoms);
                    let go_left = cmp != Ordering::Greater;
                    grandparent_route = parent_route;
                    parent_route = Some((cur, go_left));
                    if go_left {
                        upper_route = Some(cur);
                        cur = r.left.load(AtomicOrdering::Acquire);
                    } else {
                        lower_route = Some(cur);
                        cur = r.right.load(AtomicOrdering::Acquire);
                    }
                    depth += 1;
                }
                CatreeNode::Base(b) => {
                    return (
                        RouteStep {
                            base_id: cur,
                            depth,
                            parent_route,
                            grandparent_route,
                            upper_route,
                            lower_route,
                        },
                        b,
                    );
                }
            }
        }
    }

    /// Routes to the first or last base whose key range can match the prefix.
    fn route_partly_bound<'a, S: TermSource<'a>>(
        &self,
        src: S,
        pb: RawWord,
        atoms: Option<&AtomTable>,
        forward: bool,
    ) -> (RouteStep, &CatreeBaseNode) {
        let Some(atoms_ref) = atoms else {
            return self.route_extreme(forward);
        };
        let mut cur = self.root.load(AtomicOrdering::Acquire);
        let mut depth = 0usize;
        let mut parent_route: Option<(u32, bool)> = None;
        let mut grandparent_route: Option<(u32, bool)> = None;
        let mut upper_route: Option<u32> = None;
        let mut lower_route: Option<u32> = None;
        loop {
            match self.node(cur) {
                CatreeNode::Route(r) => {
                    let ord = cmp_partly_bound(src, pb, &r.split_row, r.split_key_word, atoms_ref);
                    let go_left = if forward {
                        // The pivot belongs to the right base. Prefix equality
                        // can also include smaller keys in the left base.
                        ord == Ordering::Less
                            || (ord == Ordering::Equal && !ms_is_fully_bound(src, pb, atoms_ref))
                    } else {
                        ord == Ordering::Less
                    };
                    grandparent_route = parent_route;
                    parent_route = Some((cur, go_left));
                    if go_left {
                        upper_route = Some(cur);
                        cur = r.left.load(AtomicOrdering::Acquire);
                    } else {
                        lower_route = Some(cur);
                        cur = r.right.load(AtomicOrdering::Acquire);
                    }
                    depth += 1;
                }
                CatreeNode::Base(b) => {
                    return (
                        RouteStep {
                            base_id: cur,
                            depth,
                            parent_route,
                            grandparent_route,
                            upper_route,
                            lower_route,
                        },
                        b,
                    );
                }
            }
        }
    }

    #[inline]
    fn with_read_base<'a, S: TermSource<'a>, R>(
        &self,
        src: S,
        key: RawWord,
        atoms: Option<&AtomTable>,
        f: impl FnOnce(&OrderedSetStore) -> R,
    ) -> R {
        loop {
            let (step, base) = self.route_to_base(src, key, atoms);
            match base.lock.0.try_read() {
                Ok(guard) => {
                    if !guard.valid {
                        continue;
                    }
                    let out = f(&guard.store);
                    let want_join = guard.lock_stat < CATREE_JOIN_THRESHOLD
                        && step.parent_route.is_some()
                        && (tls_catree_next_rand() & 0xFF80_0000) == 0;
                    drop(guard);
                    if want_join {
                        self.try_join_base(&step, atoms);
                    }
                    return out;
                }
                Err(TryLockError::WouldBlock) => {
                    let guard = base.lock.0.read().unwrap();
                    if !guard.valid {
                        continue;
                    }
                    return f(&guard.store);
                }
                Err(TryLockError::Poisoned(e)) => {
                    let guard = e.into_inner();
                    if !guard.valid {
                        continue;
                    }
                    return f(&guard.store);
                }
            }
        }
    }

    #[inline]
    fn with_read_base_in_heap<R>(
        &self,
        heap: &mut HeapMut<'_>,
        key: RawWord,
        atoms: Option<&AtomTable>,
        f: impl FnOnce(&OrderedSetStore, &mut HeapMut<'_>) -> R,
    ) -> R {
        loop {
            let (step, base) = self.route_to_base(&*heap, key, atoms);
            match base.lock.0.try_read() {
                Ok(guard) => {
                    if !guard.valid {
                        continue;
                    }
                    let out = f(&guard.store, heap);
                    let want_join = guard.lock_stat < CATREE_JOIN_THRESHOLD
                        && step.parent_route.is_some()
                        && (tls_catree_next_rand() & 0xFF80_0000) == 0;
                    drop(guard);
                    if want_join {
                        self.try_join_base(&step, atoms);
                    }
                    return out;
                }
                Err(TryLockError::WouldBlock) => {
                    let guard = base.lock.0.read().unwrap();
                    if !guard.valid {
                        continue;
                    }
                    return f(&guard.store, heap);
                }
                Err(TryLockError::Poisoned(e)) => {
                    let guard = e.into_inner();
                    if !guard.valid {
                        continue;
                    }
                    return f(&guard.store, heap);
                }
            }
        }
    }

    #[inline]
    fn with_write_base_in_heap<R>(
        &self,
        heap: &mut HeapMut<'_>,
        key: RawWord,
        atoms: Option<&AtomTable>,
        f: impl FnOnce(&mut OrderedSetStore, &mut HeapMut<'_>) -> R,
    ) -> R {
        loop {
            let (step, base) = self.route_to_base(&*heap, key, atoms);
            let (mut guard, contended) = match base.lock.0.try_write() {
                Ok(g) => (g, false),
                Err(TryLockError::WouldBlock) => (base.lock.0.write().unwrap(), true),
                Err(TryLockError::Poisoned(e)) => (e.into_inner(), false),
            };
            if !guard.valid {
                continue;
            }
            if self.debug_random_split_join {
                if (tls_catree_next_rand() & 7) == 0 {
                    guard.lock_stat = CATREE_SPLIT_THRESHOLD + 1;
                } else if (tls_catree_next_rand() & 15) == 1 {
                    guard.lock_stat = CATREE_JOIN_THRESHOLD - 1;
                }
            } else if contended {
                guard.lock_stat = guard.lock_stat.saturating_add(CATREE_CONTENDED_BUMP);
            } else {
                guard.lock_stat = guard.lock_stat.saturating_add(CATREE_UNCONTENDED_GRAVITY);
            }

            let out = f(&mut guard.store, heap);

            let min_split = if self.debug_random_split_join {
                4
            } else {
                CATREE_MIN_SPLIT_SIZE
            };
            if guard.lock_stat > CATREE_SPLIT_THRESHOLD
                && step.depth < CATREE_MAX_ROUTE_HEIGHT
                && guard.store.len() >= min_split
            {
                self.try_split_locked(&step, &mut guard, atoms);
            } else if guard.lock_stat < CATREE_JOIN_THRESHOLD && step.parent_route.is_some() {
                drop(guard);
                self.try_join_base(&step, atoms);
            }
            return out;
        }
    }

    #[inline]
    fn with_write_base<'a, S: TermSource<'a>, R>(
        &self,
        src: S,
        key: RawWord,
        atoms: Option<&AtomTable>,
        f: impl FnOnce(&mut OrderedSetStore) -> R,
    ) -> R {
        loop {
            let (step, base) = self.route_to_base(src, key, atoms);
            let (mut guard, contended) = match base.lock.0.try_write() {
                Ok(g) => (g, false),
                Err(TryLockError::WouldBlock) => (base.lock.0.write().unwrap(), true),
                Err(TryLockError::Poisoned(e)) => (e.into_inner(), false),
            };
            if !guard.valid {
                continue;
            }
            if self.debug_random_split_join {
                if (tls_catree_next_rand() & 7) == 0 {
                    guard.lock_stat = CATREE_SPLIT_THRESHOLD + 1;
                } else if (tls_catree_next_rand() & 15) == 1 {
                    guard.lock_stat = CATREE_JOIN_THRESHOLD - 1;
                }
            } else if contended {
                guard.lock_stat = guard.lock_stat.saturating_add(CATREE_CONTENDED_BUMP);
            } else {
                guard.lock_stat = guard.lock_stat.saturating_add(CATREE_UNCONTENDED_GRAVITY);
            }

            let out = f(&mut guard.store);

            let min_split = if self.debug_random_split_join {
                4
            } else {
                CATREE_MIN_SPLIT_SIZE
            };
            if guard.lock_stat > CATREE_SPLIT_THRESHOLD
                && step.depth < CATREE_MAX_ROUTE_HEIGHT
                && guard.store.len() >= min_split
            {
                self.try_split_locked(&step, &mut guard, atoms);
            } else if guard.lock_stat < CATREE_JOIN_THRESHOLD && step.parent_route.is_some() {
                drop(guard);
                self.try_join_base(&step, atoms);
            }
            return out;
        }
    }

    #[cold]
    #[inline(never)]
    fn try_split_locked(
        &self,
        step: &RouteStep,
        guard: &mut CatreeBaseState,
        atoms: Option<&AtomTable>,
    ) {
        let Ok(_adapt) = self.adapt_lock.try_lock() else {
            guard.lock_stat = 0;
            return;
        };
        if let Some((parent_id, from_left)) = step.parent_route {
            let CatreeNode::Route(pr) = self.node(parent_id) else {
                return;
            };
            let cur_child = if from_left {
                pr.left.load(AtomicOrdering::Acquire)
            } else {
                pr.right.load(AtomicOrdering::Acquire)
            };
            if cur_child != step.base_id {
                return;
            }
        } else if self.root.load(AtomicOrdering::Acquire) != step.base_id {
            return;
        }

        if self.next_id.load(AtomicOrdering::Relaxed) + 3 > CATREE_MAX_NODES {
            guard.lock_stat = 0;
            return;
        }
        debug_assert!(guard.store.len() >= 2);
        let mut all_entries = guard.store.drain_sorted();
        let mid = all_entries.len() / 2;
        let right_entries = all_entries.split_off(mid);

        let split_sample = &right_entries[0];
        let (split_row, split_key_word) = split_sample
            .row
            .extract_key_only_pivot(split_sample.key_word);
        let split_inline_key = inline_key_of(split_key_word);

        let left_store = OrderedSetStore::from_sorted_vec(all_entries, atoms);
        let right_store = OrderedSetStore::from_sorted_vec(right_entries, atoms);

        let left_id = self.alloc_node(CatreeNode::Base(CatreeBaseNode {
            lock: CacheAlignedRwLock(RwLock::new(CatreeBaseState {
                valid: true,
                lock_stat: 0,
                store: left_store,
            })),
        }));
        let right_id = self.alloc_node(CatreeNode::Base(CatreeBaseNode {
            lock: CacheAlignedRwLock(RwLock::new(CatreeBaseState {
                valid: true,
                lock_stat: 0,
                store: right_store,
            })),
        }));
        let route_id = self.alloc_node(CatreeNode::Route(CatreeRouteNode {
            split_row,
            split_key_word,
            split_inline_key,
            left: AtomicU32::new(left_id),
            right: AtomicU32::new(right_id),
        }));

        if let Some((parent_id, from_left)) = step.parent_route {
            if let CatreeNode::Route(pr) = self.node(parent_id) {
                if from_left {
                    pr.left.store(route_id, AtomicOrdering::Release);
                } else {
                    pr.right.store(route_id, AtomicOrdering::Release);
                }
            }
        } else {
            self.root.store(route_id, AtomicOrdering::Release);
        }
        guard.valid = false;
    }

    #[cold]
    #[inline(never)]
    fn try_join_base(&self, step: &RouteStep, atoms: Option<&AtomTable>) {
        let Some((parent_id, _)) = step.parent_route else {
            return;
        };
        let Ok(_adapt) = self.adapt_lock.try_lock() else {
            return;
        };
        // Verify grandparent still points to `parent_id`.
        if let Some((gp_id, gp_left)) = step.grandparent_route {
            let CatreeNode::Route(gpr) = self.node(gp_id) else {
                return;
            };
            let child = if gp_left {
                gpr.left.load(AtomicOrdering::Acquire)
            } else {
                gpr.right.load(AtomicOrdering::Acquire)
            };
            if child != parent_id {
                return;
            }
        } else if self.root.load(AtomicOrdering::Acquire) != parent_id {
            return;
        }

        let CatreeNode::Route(pr) = self.node(parent_id) else {
            return;
        };
        let left_id = pr.left.load(AtomicOrdering::Acquire);
        let right_id = pr.right.load(AtomicOrdering::Acquire);
        let (CatreeNode::Base(left_base), CatreeNode::Base(right_base)) =
            (self.node(left_id), self.node(right_id))
        else {
            return;
        };
        let Ok(mut left_guard) = left_base.lock.0.try_write() else {
            return;
        };
        let Ok(mut right_guard) = right_base.lock.0.try_write() else {
            return;
        };
        if !left_guard.valid || !right_guard.valid {
            return;
        }
        if self.next_id.load(AtomicOrdering::Relaxed) >= CATREE_MAX_NODES {
            return;
        }
        let mut merged = left_guard.store.drain_sorted();
        let right_sorted = right_guard.store.drain_sorted();
        merged.extend(right_sorted);
        let merged_store = OrderedSetStore::from_sorted_vec(merged, atoms);

        let merged_id = self.alloc_node(CatreeNode::Base(CatreeBaseNode {
            lock: CacheAlignedRwLock(RwLock::new(CatreeBaseState {
                valid: true,
                lock_stat: 0,
                store: merged_store,
            })),
        }));

        if let Some((gp_id, gp_left)) = step.grandparent_route {
            if let CatreeNode::Route(gpr) = self.node(gp_id) {
                if gp_left {
                    gpr.left.store(merged_id, AtomicOrdering::Release);
                } else {
                    gpr.right.store(merged_id, AtomicOrdering::Release);
                }
            }
        } else {
            self.root.store(merged_id, AtomicOrdering::Release);
        }
        left_guard.valid = false;
        right_guard.valid = false;
    }

    fn visit_all_bases(&self, atoms: Option<&AtomTable>, mut f: impl FnMut(&OrderedSetStore)) {
        let mut next_route: Option<u32> = None;
        let mut first = true;
        loop {
            let (step, base) = if first {
                self.route_extreme(true)
            } else if let Some(rid) = next_route {
                let CatreeNode::Route(r) = self.node(rid) else {
                    break;
                };
                self.route_to_base(&r.split_row, r.split_key_word, atoms)
            } else {
                break;
            };
            let guard = base.lock.0.read().unwrap();
            if !guard.valid {
                continue;
            }
            f(&guard.store);
            next_route = step.upper_route;
            first = false;
            drop(guard);
            if next_route.is_none() {
                break;
            }
        }
    }

    fn first_copy(&self, heap: &mut HeapMut<'_>, atoms: Option<&AtomTable>) -> Option<RawWord> {
        let mut next_route: Option<u32> = None;
        let mut first = true;
        loop {
            let (step, base) = if first {
                self.route_extreme(true)
            } else {
                let rid = next_route?;
                let CatreeNode::Route(r) = self.node(rid) else {
                    return None;
                };
                self.route_to_base(&r.split_row, r.split_key_word, atoms)
            };
            let guard = base.lock.0.read().unwrap();
            if !guard.valid {
                continue;
            }
            if let Some(e) = guard.store.first() {
                return Some(e.row.copy_to_heap(heap, e.key_word));
            }
            next_route = step.upper_route;
            first = false;
            drop(guard);
            next_route?;
        }
    }

    fn last_copy(&self, heap: &mut HeapMut<'_>, atoms: Option<&AtomTable>) -> Option<RawWord> {
        let mut prev_route: Option<u32> = None;
        let mut first = true;
        loop {
            let (step, base) = if first {
                self.route_extreme(false)
            } else {
                let rid = prev_route?;
                self.route_strictly_before_route(rid, atoms)
            };
            let guard = base.lock.0.read().unwrap();
            if !guard.valid {
                continue;
            }
            if let Some(e) = guard.store.last() {
                return Some(e.row.copy_to_heap(heap, e.key_word));
            }
            prev_route = step.lower_route;
            first = false;
            drop(guard);
            prev_route?;
        }
    }

    fn next_copy(
        &self,
        heap: &mut HeapMut<'_>,
        key: RawWord,
        atoms: Option<&AtomTable>,
    ) -> Option<RawWord> {
        let mut next_route = loop {
            let (step, base) = self.route_to_base(&*heap, key, atoms);
            let guard = base.lock.0.read().unwrap();
            if !guard.valid {
                continue;
            }
            if let Some(e) = guard.store.next_entry(&*heap, key, atoms) {
                return Some(e.row.copy_to_heap(heap, e.key_word));
            }
            break step.upper_route;
        };
        while let Some(rid) = next_route {
            let CatreeNode::Route(r) = self.node(rid) else {
                return None;
            };
            let (step, base) = self.route_to_base(&r.split_row, r.split_key_word, atoms);
            let guard = base.lock.0.read().unwrap();
            if !guard.valid {
                continue;
            }
            if let Some(e) = guard
                .store
                .cursor_across_pivot(r, atoms, true)
                .next_forward()
            {
                return Some(e.row.copy_to_heap(heap, e.key_word));
            }
            next_route = step.upper_route;
        }
        None
    }

    fn prev_copy(
        &self,
        heap: &mut HeapMut<'_>,
        key: RawWord,
        atoms: Option<&AtomTable>,
    ) -> Option<RawWord> {
        let mut prev_route = loop {
            let (step, base) = self.route_to_base(&*heap, key, atoms);
            let guard = base.lock.0.read().unwrap();
            if !guard.valid {
                continue;
            }
            if let Some(e) = guard.store.prev_entry(&*heap, key, atoms) {
                return Some(e.row.copy_to_heap(heap, e.key_word));
            }
            break step.lower_route;
        };
        while let Some(rid) = prev_route {
            let CatreeNode::Route(r) = self.node(rid) else {
                return None;
            };
            let (step, base) = self.route_strictly_before_route(rid, atoms);
            let guard = base.lock.0.read().unwrap();
            if !guard.valid {
                continue;
            }
            if let Some(e) = guard
                .store
                .cursor_across_pivot(r, atoms, false)
                .next_backward()
            {
                return Some(e.row.copy_to_heap(heap, e.key_word));
            }
            prev_route = step.lower_route;
        }
        None
    }

    fn slot_copy(
        &self,
        heap: &mut HeapMut<'_>,
        mut rank: usize,
        atoms: Option<&AtomTable>,
    ) -> Option<RawWord> {
        let mut next_route: Option<u32> = None;
        let mut first = true;
        loop {
            let (step, base) = if first {
                self.route_extreme(true)
            } else {
                let rid = next_route?;
                let CatreeNode::Route(r) = self.node(rid) else {
                    return None;
                };
                self.route_to_base(&r.split_row, r.split_key_word, atoms)
            };
            let guard = base.lock.0.read().unwrap();
            if !guard.valid {
                continue;
            }
            let base_len = guard.store.len();
            if rank < base_len {
                let e = guard.store.get_by_rank(rank)?;
                let copied = e.row.copy_to_heap(heap, e.row.root);
                return Some(heap.alloc_cons(copied, RawWord::nil()));
            }
            rank -= base_len;
            next_route = step.upper_route;
            first = false;
            drop(guard);
            next_route?;
        }
    }

    fn select_delete(
        &self,
        ms: &CompiledMatchSpec,
        atoms: Option<&AtomTable>,
        host: &dyn Host,
        retired_rows: &mut Vec<DetachedRow>,
        retired_stores: &mut Vec<OrderedSetStore>,
    ) -> (usize, i64) {
        let mut scan = ScanState::new();
        let mut deleted = 0usize;
        let mut word_delta = 0i64;
        let mut next_route: Option<u32> = None;
        let mut first = true;
        loop {
            let (step, base) = if first {
                self.route_extreme(true)
            } else if let Some(rid) = next_route {
                let CatreeNode::Route(r) = self.node(rid) else {
                    break;
                };
                self.route_to_base(&r.split_row, r.split_key_word, atoms)
            } else {
                break;
            };
            let mut guard = base.lock.0.write().unwrap();
            if !guard.valid {
                continue;
            }
            let (n, words) = guard.store.remove_matching(
                |row| ms.matches_true(row, &mut scan, atoms, host),
                retired_rows,
                retired_stores,
            );
            deleted += n;
            word_delta -= words as i64;
            next_route = step.upper_route;
            first = false;
            drop(guard);
            if next_route.is_none() {
                break;
            }
        }
        (deleted, word_delta)
    }

    #[allow(clippy::too_many_arguments)]
    fn ordered_select_walk(
        &self,
        heap: &mut HeapMut<'_>,
        ms: &CompiledMatchSpec,
        atoms: Option<&AtomTable>,
        host: &dyn Host,
        from: WalkFrom,
        backward: bool,
        end_condition: Option<RawWord>,
        chunk: usize,
        budget: usize,
        mut found: Option<&mut Vec<RawWord>>,
        got: &mut usize,
    ) -> OrderedWalk {
        let forward = !backward;
        let mut scan = ScanState::new();
        let mut last_key_in_heap: Option<RawWord> = None;
        let mut visits = 0usize;
        let mut exhausted = false;
        let past_end = if backward {
            Ordering::Greater
        } else {
            Ordering::Less
        };

        let mut boundary_route: Option<u32> = None;
        let mut initial_pass = true;

        'bases: loop {
            let (step, base) = if initial_pass {
                match from {
                    WalkFrom::End => self.route_extreme(forward),
                    WalkFrom::After(k) => self.route_to_base(&*heap, k, atoms),
                    WalkFrom::PartlyBound(pb) => {
                        self.route_partly_bound(&*heap, pb, atoms, forward)
                    }
                }
            } else if forward {
                let Some(rid) = boundary_route else {
                    break;
                };
                let CatreeNode::Route(r) = self.node(rid) else {
                    break;
                };
                self.route_to_base(&r.split_row, r.split_key_word, atoms)
            } else {
                let Some(rid) = boundary_route else {
                    break;
                };
                self.route_strictly_before_route(rid, atoms)
            };

            let guard = base.lock.0.read().unwrap();
            if !guard.valid {
                continue;
            }

            let mut cursor = if initial_pass {
                match from {
                    WalkFrom::End => {
                        if forward {
                            guard.store.cursor_first()
                        } else {
                            guard.store.cursor_last()
                        }
                    }
                    WalkFrom::After(key) => guard.store.cursor_after(&*heap, key, atoms, forward),
                    WalkFrom::PartlyBound(pb) => {
                        guard.store.cursor_partly_bound(&*heap, pb, atoms, forward)
                    }
                }
            } else {
                let rid = boundary_route.expect("cross-base walk has a pivot");
                let CatreeNode::Route(pivot) = self.node(rid) else {
                    unreachable!("cross-base boundary is a route");
                };
                // A join can widen the routed base across this old pivot.
                // Resume at the boundary already reached by the walk.
                guard.store.cursor_across_pivot(pivot, atoms, forward)
            };

            let mut base_last: Option<&OrderedEntry> = None;
            let mut hit_end = false;
            while let Some(entry) = cursor.next(forward) {
                if let (Some(end), Some(atoms_ref)) = (end_condition, atoms)
                    && cmp_partly_bound(&*heap, end, &entry.row, entry.key_word, atoms_ref)
                        == past_end
                {
                    hit_end = true;
                    break;
                }
                base_last = Some(entry);
                eval_and_take_match(
                    ms,
                    &entry.row,
                    &mut scan,
                    atoms,
                    host,
                    heap,
                    found.as_deref_mut(),
                    got,
                );
                visits += 1;
                if visits >= budget {
                    exhausted = true;
                    break;
                }
                if chunk > 0 && *got == chunk {
                    break;
                }
            }
            if let Some(e) = base_last {
                // Preserve the last visited key if later bases yield no visits.
                last_key_in_heap = Some(e.row.copy_to_heap(heap, e.key_word));
            }
            boundary_route = if forward {
                step.upper_route
            } else {
                step.lower_route
            };
            initial_pass = false;
            drop(guard);

            if hit_end || exhausted || (chunk > 0 && *got == chunk) || boundary_route.is_none() {
                break 'bases;
            }
        }

        OrderedWalk {
            last: last_key_in_heap,
            exhausted,
            visited: visits,
        }
    }
}

/// Safe-Rust (`#![forbid(unsafe_code)]`) contention-adapting `ordered_set` tree (`DbTableCATree`)
/// backed by 64 `128 B`-aligned topology reader stripes so normal operations avoid cross-core
/// cache-line bouncing while `delete_all_objects` and multi-row mutations can atomically swap or
/// lock the entire topology and drop all retired route/base nodes.
struct DbTableCATree {
    topology_stripes: Box<[CacheAlignedRwLock<Arc<CatreeTopology>>], OriginAlloc<Ets>>,
    debug_random_split_join: bool,
}

impl DbTableCATree {
    fn new(debug_random_split_join: bool) -> Self {
        let initial = Arc::new(CatreeTopology::new(debug_random_split_join));
        let mut stripes: Vec<CacheAlignedRwLock<Arc<CatreeTopology>>, OriginAlloc<Ets>> =
            Vec::with_capacity_in(ETS_COUNTER_STRIPES, OriginAlloc::new());
        for _ in 0..ETS_COUNTER_STRIPES {
            stripes.push(CacheAlignedRwLock(RwLock::new(Arc::clone(&initial))));
        }
        Self {
            topology_stripes: stripes.into_boxed_slice(),
            debug_random_split_join,
        }
    }

    #[inline(always)]
    fn read_topo(&self) -> std::sync::RwLockReadGuard<'_, Arc<CatreeTopology>> {
        self.topology_stripes[tls_ets_stripe()]
            .0
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn write_exclusive<R>(&self, f: impl FnOnce(&CatreeTopology) -> R) -> R {
        let mut guards = Vec::with_capacity(ETS_COUNTER_STRIPES);
        for stripe in self.topology_stripes.iter() {
            guards.push(
                stripe
                    .0
                    .write()
                    .unwrap_or_else(std::sync::PoisonError::into_inner),
            );
        }
        f(&guards[0])
    }

    fn reset_and_count_clear(&self) -> (usize, usize, Arc<CatreeTopology>) {
        let mut guards = Vec::with_capacity(ETS_COUNTER_STRIPES);
        for stripe in self.topology_stripes.iter() {
            guards.push(
                stripe
                    .0
                    .write()
                    .unwrap_or_else(std::sync::PoisonError::into_inner),
            );
        }
        let retired = Arc::clone(&guards[0]);
        let mut old_len = 0usize;
        let mut old_words = 0usize;
        {
            let old_topo = &*guards[0];
            let used = old_topo
                .next_id
                .load(AtomicOrdering::Relaxed)
                .min(CATREE_MAX_NODES);
            for id in 0..used {
                if let Some((chunk_idx, off)) = CatreeTopology::chunk_coords(id as u32)
                    && let Some(chunk) = old_topo.chunks[chunk_idx].get()
                    && let Some(CatreeNode::Base(base)) = chunk[off].get()
                {
                    let st = base
                        .lock
                        .0
                        .read()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    if st.valid {
                        old_len += st.store.len();
                        old_words += st.store.word_count;
                    }
                }
            }
        }
        let fresh = Arc::new(CatreeTopology::new(self.debug_random_split_join));
        for g in &mut guards {
            **g = Arc::clone(&fresh);
        }
        (old_len, old_words, retired)
    }

    #[inline]
    fn with_read_base<'a, S: TermSource<'a>, R>(
        &self,
        src: S,
        key: RawWord,
        atoms: Option<&AtomTable>,
        f: impl FnOnce(&OrderedSetStore) -> R,
    ) -> R {
        let topo = self.read_topo();
        topo.with_read_base(src, key, atoms, f)
    }

    #[inline]
    fn with_read_base_in_heap<R>(
        &self,
        heap: &mut HeapMut<'_>,
        key: RawWord,
        atoms: Option<&AtomTable>,
        f: impl FnOnce(&OrderedSetStore, &mut HeapMut<'_>) -> R,
    ) -> R {
        let topo = self.read_topo();
        topo.with_read_base_in_heap(heap, key, atoms, f)
    }

    #[inline]
    fn with_write_base_in_heap<R>(
        &self,
        heap: &mut HeapMut<'_>,
        key: RawWord,
        atoms: Option<&AtomTable>,
        f: impl FnOnce(&mut OrderedSetStore, &mut HeapMut<'_>) -> R,
    ) -> R {
        let topo = self.read_topo();
        topo.with_write_base_in_heap(heap, key, atoms, f)
    }

    #[inline]
    fn with_write_base<'a, S: TermSource<'a>, R>(
        &self,
        src: S,
        key: RawWord,
        atoms: Option<&AtomTable>,
        f: impl FnOnce(&mut OrderedSetStore) -> R,
    ) -> R {
        let topo = self.read_topo();
        topo.with_write_base(src, key, atoms, f)
    }

    fn visit_all_bases(&self, atoms: Option<&AtomTable>, f: impl FnMut(&OrderedSetStore)) {
        let topo = self.read_topo();
        topo.visit_all_bases(atoms, f);
    }

    fn first_copy(&self, heap: &mut HeapMut<'_>, atoms: Option<&AtomTable>) -> Option<RawWord> {
        let topo = self.read_topo();
        topo.first_copy(heap, atoms)
    }

    fn last_copy(&self, heap: &mut HeapMut<'_>, atoms: Option<&AtomTable>) -> Option<RawWord> {
        let topo = self.read_topo();
        topo.last_copy(heap, atoms)
    }

    fn next_copy(
        &self,
        heap: &mut HeapMut<'_>,
        key: RawWord,
        atoms: Option<&AtomTable>,
    ) -> Option<RawWord> {
        let topo = self.read_topo();
        topo.next_copy(heap, key, atoms)
    }

    fn prev_copy(
        &self,
        heap: &mut HeapMut<'_>,
        key: RawWord,
        atoms: Option<&AtomTable>,
    ) -> Option<RawWord> {
        let topo = self.read_topo();
        topo.prev_copy(heap, key, atoms)
    }

    fn slot_copy(
        &self,
        heap: &mut HeapMut<'_>,
        rank: usize,
        atoms: Option<&AtomTable>,
    ) -> Option<RawWord> {
        let topo = self.read_topo();
        topo.slot_copy(heap, rank, atoms)
    }

    fn select_delete(
        &self,
        ms: &CompiledMatchSpec,
        atoms: Option<&AtomTable>,
        host: &dyn Host,
        retired_rows: &mut Vec<DetachedRow>,
        retired_stores: &mut Vec<OrderedSetStore>,
    ) -> (usize, i64) {
        self.read_topo()
            .select_delete(ms, atoms, host, retired_rows, retired_stores)
    }

    #[allow(clippy::too_many_arguments)]
    fn ordered_select_walk(
        &self,
        heap: &mut HeapMut<'_>,
        ms: &CompiledMatchSpec,
        atoms: Option<&AtomTable>,
        host: &dyn Host,
        from: WalkFrom,
        backward: bool,
        end_condition: Option<RawWord>,
        chunk: usize,
        budget: usize,
        found: Option<&mut Vec<RawWord>>,
        got: &mut usize,
    ) -> OrderedWalk {
        let topo = self.read_topo();
        topo.ordered_select_walk(
            heap,
            ms,
            atoms,
            host,
            from,
            backward,
            end_condition,
            chunk,
            budget,
            found,
            got,
        )
    }
}

// ============================================================================
// Counter Update Spec (`{Pos, Incr}` / `{Pos, Incr, Threshold, SetValue}`)
// ============================================================================

/// Argument to `EtsTable::update_counter_in_heap`.
#[derive(Clone, Copy, Debug)]
pub struct CounterOp {
    pub pos_1based: usize,
    pub incr: RawWord,
    pub threshold: Option<(RawWord, RawWord)>,
}

impl CounterOp {
    #[inline]
    pub const fn incr(pos_1based: usize, incr: RawWord) -> Self {
        Self {
            pos_1based,
            incr,
            threshold: None,
        }
    }

    #[inline]
    pub const fn with_threshold(
        pos_1based: usize,
        incr: RawWord,
        threshold: RawWord,
        set_value: RawWord,
    ) -> Self {
        Self {
            pos_1based,
            incr,
            threshold: Some((threshold, set_value)),
        }
    }
}

// ============================================================================
// Unified 4-Mode `EtsTable`
// ============================================================================

enum EtsStorage {
    Set(Box<[CacheAlignedRwLock<SetShard>], OriginAlloc<Ets>>),
    OrderedSet(CacheAlignedRwLock<OrderedSetStore>),
    OrderedCatree(Box<DbTableCATree, OriginAlloc<Ets>>),
    Bag {
        shards: Box<[CacheAlignedRwLock<BagShard>], OriginAlloc<Ets>>,
        dedup_rows: bool,
    },
}

/// Complete 4-mode `SPACE_DETACHED` ETS table (`Set`, `OrderedSet`, `Bag`, `DuplicateBag`)
/// backed by `OriginAlloc<Ets>`.
pub struct EtsTable {
    table_type: EtsTableType,
    keypos_1based: usize,
    shard_mask: usize,
    lock_count: usize,
    atoms: Option<Arc<AtomTable>>,
    fix_count: AtomicUsize,
    // Logical deletions reported by diagnostics during fixation.
    kept: AtomicUsize,
    counter_stripes: Option<Box<[CounterStripe; ETS_COUNTER_STRIPES], OriginAlloc<Ets>>>,
    storage: EtsStorage,
}

#[inline]
fn hash_lock_count_for(opts: EtsTableOptions, default_shards: usize) -> usize {
    if opts.private {
        return 1;
    }
    match opts.write_concurrency {
        EtsWriteConcurrency::Off => default_shards,
        EtsWriteConcurrency::On => 64,
        EtsWriteConcurrency::Auto => {
            if opts.read_concurrency {
                128
            } else {
                64
            }
        }
        EtsWriteConcurrency::ExplicitLocks(n) => (n.clamp(64, 32_768).next_power_of_two()) as usize,
    }
}

impl EtsTable {
    /// Creates a table without an atom-name resolver. Use [`Self::with_atoms`]
    /// for BEAM ordering of atom and node names.
    pub fn new(table_type: EtsTableType, keypos_1based: usize) -> Result<Self, HeapErr> {
        Self::create(
            table_type,
            keypos_1based,
            None,
            EtsTableOptions::default(),
            ETS_SHARDS,
        )
    }

    pub fn with_atoms(
        table_type: EtsTableType,
        keypos_1based: usize,
        atoms: Arc<AtomTable>,
    ) -> Result<Self, HeapErr> {
        Self::create(
            table_type,
            keypos_1based,
            Some(atoms),
            EtsTableOptions::default(),
            ETS_SHARDS,
        )
    }

    pub fn with_options(
        table_type: EtsTableType,
        keypos_1based: usize,
        atoms: Option<Arc<AtomTable>>,
        opts: EtsTableOptions,
    ) -> Result<Self, HeapErr> {
        Self::create(table_type, keypos_1based, atoms, opts, 1)
    }

    fn create(
        table_type: EtsTableType,
        keypos_1based: usize,
        atoms: Option<Arc<AtomTable>>,
        opts: EtsTableOptions,
        off_hash_shards: usize,
    ) -> Result<Self, HeapErr> {
        if keypos_1based == 0 {
            return Err(HeapErr::BadArg);
        }
        let use_catree = table_type == EtsTableType::OrderedSet
            && !opts.private
            && matches!(
                opts.write_concurrency,
                EtsWriteConcurrency::On | EtsWriteConcurrency::Auto
            );
        let use_decentralized = opts.decentralized_counters || use_catree;

        let (storage, shard_mask, lock_count) = match table_type {
            EtsTableType::Set => {
                let n = hash_lock_count_for(opts, off_hash_shards).next_power_of_two();
                let mut vec: Vec<CacheAlignedRwLock<SetShard>, OriginAlloc<Ets>> =
                    Vec::with_capacity_in(n, OriginAlloc::new());
                for _ in 0..n {
                    vec.push(CacheAlignedRwLock(RwLock::new(SetShard::default())));
                }
                (EtsStorage::Set(vec.into_boxed_slice()), n - 1, n)
            }
            EtsTableType::OrderedSet => {
                if use_catree {
                    (
                        EtsStorage::OrderedCatree(Box::new_in(
                            DbTableCATree::new(opts.debug_random_split_join),
                            OriginAlloc::new(),
                        )),
                        0,
                        64,
                    )
                } else {
                    (
                        EtsStorage::OrderedSet(CacheAlignedRwLock(RwLock::new(
                            OrderedSetStore::new(),
                        ))),
                        0,
                        1,
                    )
                }
            }
            EtsTableType::Bag | EtsTableType::DuplicateBag => {
                let n = hash_lock_count_for(opts, off_hash_shards).next_power_of_two();
                let mut vec: Vec<CacheAlignedRwLock<BagShard>, OriginAlloc<Ets>> =
                    Vec::with_capacity_in(n, OriginAlloc::new());
                for _ in 0..n {
                    vec.push(CacheAlignedRwLock(RwLock::new(BagShard::default())));
                }
                (
                    EtsStorage::Bag {
                        shards: vec.into_boxed_slice(),
                        dedup_rows: table_type == EtsTableType::Bag,
                    },
                    n - 1,
                    n,
                )
            }
        };

        let counter_stripes = if use_decentralized {
            Some(Box::new_in(
                core::array::from_fn(|_| CounterStripe::new()),
                OriginAlloc::new(),
            ))
        } else {
            None
        };

        Ok(Self {
            table_type,
            keypos_1based,
            shard_mask,
            lock_count,
            atoms,
            fix_count: AtomicUsize::new(0),
            kept: AtomicUsize::new(0),
            counter_stripes,
            storage,
        })
    }

    #[inline(always)]
    fn record_deltas(&self, item_delta: i64, word_delta: i64) {
        if (item_delta != 0 || word_delta != 0)
            && let Some(stripes) = &self.counter_stripes
        {
            let s = &stripes[tls_ets_stripe()];
            if item_delta != 0 {
                s.item_delta.fetch_add(item_delta, AtomicOrdering::Relaxed);
            }
            if word_delta != 0 {
                s.word_delta.fetch_add(word_delta, AtomicOrdering::Relaxed);
            }
        }
    }

    #[inline(always)]
    /// Configured lock count. An adaptive ordered table can change its base
    /// layout independently of this value.
    pub const fn lock_count(&self) -> usize {
        self.lock_count
    }

    /// Bytes the table's own structures hold under `OriginAlloc<Ets>`, read from
    /// the buffers its storage owns: the lock-shard or topology-stripe array,
    /// the shards' initial slot arrays, the counter stripes, and an adaptive
    /// tree's first node chunk. Rows are not included (see [`Self::word_count`]).
    ///
    /// The result tracks the table's current allocations, so a caller wanting
    /// the structural base reads it before the first insert.
    pub fn base_bytes(&self) -> usize {
        fn slots_bytes<T>(slots: &[T], overflow: &Vec<T, OriginAlloc<Ets>>) -> usize {
            core::mem::size_of_val(slots) + overflow.capacity() * core::mem::size_of::<T>()
        }
        let counters = self
            .counter_stripes
            .as_deref()
            .map_or(0, core::mem::size_of_val);
        let storage = match &self.storage {
            EtsStorage::Set(shards) => {
                core::mem::size_of_val(&**shards)
                    + shards
                        .iter()
                        .map(|s| {
                            let shard = s.read().unwrap_or_else(std::sync::PoisonError::into_inner);
                            slots_bytes(&shard.slots, &shard.fixed_overflow)
                        })
                        .sum::<usize>()
            }
            EtsStorage::Bag { shards, .. } => {
                core::mem::size_of_val(&**shards)
                    + shards
                        .iter()
                        .map(|s| {
                            let shard = s.read().unwrap_or_else(std::sync::PoisonError::into_inner);
                            slots_bytes(&shard.slots, &shard.fixed_overflow)
                        })
                        .sum::<usize>()
            }
            // The non-adaptive tree is embedded in the table and empty trees
            // allocate nothing.
            EtsStorage::OrderedSet(_) => 0,
            EtsStorage::OrderedCatree(tree) => {
                core::mem::size_of::<DbTableCATree>()
                    + core::mem::size_of_val(&*tree.topology_stripes)
                    + tree
                        .read_topo()
                        .chunks
                        .iter()
                        .filter_map(OnceLock::get)
                        .map(|chunk| core::mem::size_of_val(&**chunk))
                        .sum::<usize>()
            }
        };
        counters + storage
    }

    /// Live row words. Concurrent mutations can be observed at different
    /// instants across stripes or adaptive bases.
    pub fn word_count(&self) -> u64 {
        if let Some(stripes) = &self.counter_stripes {
            let sum: i64 = stripes
                .iter()
                .map(|s| s.word_delta.load(AtomicOrdering::Relaxed))
                .sum();
            return sum.max(0) as u64;
        }
        match &self.storage {
            EtsStorage::Set(shards) => shards
                .iter()
                .map(|s| s.read().unwrap().word_count as u64)
                .sum(),
            EtsStorage::OrderedSet(store) => store.read().unwrap().word_count as u64,
            EtsStorage::OrderedCatree(tree) => {
                let mut total = 0u64;
                tree.visit_all_bases(self.atoms.as_deref(), |st| {
                    total += st.word_count as u64;
                });
                total
            }
            EtsStorage::Bag { shards, .. } => shards
                .iter()
                .map(|s| s.read().unwrap().word_count as u64)
                .sum(),
        }
    }

    /// Adjusts the table-wide fixation count. The caller serializes fixation
    /// changes and tracks per-process ownership.
    pub fn set_fixed(&self, fix: bool) {
        use core::sync::atomic::Ordering as AOrd;
        if fix {
            self.fix_count.fetch_add(1, AOrd::AcqRel);
        } else {
            let prev = self
                .fix_count
                .try_update(AOrd::AcqRel, AOrd::Acquire, |n| Some(n.saturating_sub(1)))
                .unwrap_or(0);
            if prev <= 1 && !self.is_fixed() {
                self.kept.store(0, AOrd::Relaxed);
                let atoms = self.atoms.as_deref();
                match &self.storage {
                    EtsStorage::Set(shards) => {
                        for s in shards.iter() {
                            let mut guard = s.write().unwrap();
                            if !self.is_fixed() {
                                guard.unfix_cleanup(atoms);
                            }
                        }
                    }
                    EtsStorage::Bag { shards, .. } => {
                        for s in shards.iter() {
                            let mut guard = s.write().unwrap();
                            if !self.is_fixed() {
                                guard.unfix_cleanup();
                            }
                        }
                    }
                    EtsStorage::OrderedSet(_) | EtsStorage::OrderedCatree(_) => {}
                }
            }
        }
    }

    #[inline]
    pub fn is_fixed(&self) -> bool {
        self.fix_count.load(core::sync::atomic::Ordering::Acquire) > 0
    }

    /// Records `n` objects deleted while the table is fixed.
    #[inline]
    pub fn note_kept(&self, n: usize) {
        self.kept
            .fetch_add(n, core::sync::atomic::Ordering::Relaxed);
    }

    /// Diagnostic count of deletions noted during fixation. It can be observed
    /// independently of fixation changes and does not describe retained rows.
    #[inline]
    pub fn kept(&self) -> usize {
        self.kept.load(core::sync::atomic::Ordering::Relaxed)
    }

    /// `ets:info(T, binary)`: `{Id, Size, Refc}` per binary reference visited
    /// within the per-row scan limit. Cross-shard reads can observe mutations.
    pub fn binary_infos(&self) -> Vec<(u64, usize, usize)> {
        let mut out = Vec::new();
        let mut record_row = |row: &DetachedRow| row_binary_refs(row, &mut out);
        match &self.storage {
            EtsStorage::OrderedSet(store) => {
                let guard = store.read().unwrap();
                let mut cursor = guard.cursor_first();
                while let Some(e) = cursor.next_forward() {
                    record_row(&e.row);
                }
            }
            EtsStorage::OrderedCatree(tree) => {
                tree.visit_all_bases(self.atoms.as_deref(), |st| {
                    let mut cursor = st.cursor_first();
                    while let Some(e) = cursor.next_forward() {
                        record_row(&e.row);
                    }
                });
            }
            EtsStorage::Set(shards) => {
                for s in shards.iter() {
                    let guard = s.read().unwrap();
                    for slot in guard.iter_slots() {
                        if let SetSlot::Occupied(e) = slot {
                            record_row(&e.row);
                        }
                    }
                }
            }
            EtsStorage::Bag { shards, .. } => {
                for s in shards.iter() {
                    let guard = s.read().unwrap();
                    for slot in guard.iter_slots() {
                        if let BagSlot::Occupied(e) = slot {
                            for r in &e.rows {
                                record_row(r);
                            }
                        }
                    }
                }
            }
        }
        out
    }

    /// `erts_internal:ets_lookup_binary_info/2`: the [`Self::binary_infos`]
    /// descriptors of the objects stored under `key`.
    pub fn binary_infos_for_key(
        &self,
        heap: &HeapMut<'_>,
        key: RawWord,
    ) -> Vec<(u64, usize, usize)> {
        let mut out = Vec::new();
        match &self.storage {
            EtsStorage::Set(shards) => {
                let atoms = self.atoms.as_deref();
                let hash = hash_term_exact(heap, key, atoms.and_then(AtomTable::fun_table));
                let guard = shards[(hash as usize) & self.shard_mask].read().unwrap();
                if let Some(idx) = guard.find_slot_index(heap, key, hash, atoms)
                    && let Some(SetSlot::Occupied(entry)) = guard.slot_at(idx)
                {
                    row_binary_refs(&entry.row, &mut out);
                }
            }
            EtsStorage::OrderedSet(store) => {
                let guard = store.read().unwrap();
                if let Some(entry) = guard.get(heap, key, self.atoms.as_deref()) {
                    row_binary_refs(&entry.row, &mut out);
                }
            }
            EtsStorage::OrderedCatree(tree) => {
                let atoms = self.atoms.as_deref();
                tree.with_read_base(heap, key, atoms, |st| {
                    if let Some(entry) = st.get(heap, key, atoms) {
                        row_binary_refs(&entry.row, &mut out);
                    }
                });
            }
            EtsStorage::Bag { shards, .. } => {
                let atoms = self.atoms.as_deref();
                let hash = hash_term_exact(heap, key, atoms.and_then(AtomTable::fun_table));
                let guard = shards[(hash as usize) & self.shard_mask].read().unwrap();
                if let Some(idx) = guard.find_slot_index(heap, key, hash, atoms)
                    && let Some(BagSlot::Occupied(entry)) = guard.slot_at(idx)
                {
                    for row in &entry.rows {
                        row_binary_refs(row, &mut out);
                    }
                }
            }
        }
        out
    }

    #[inline(always)]
    pub const fn table_type(&self) -> EtsTableType {
        self.table_type
    }

    #[inline(always)]
    pub const fn keypos_1based(&self) -> usize {
        self.keypos_1based
    }

    /// Number of live objects. Reads of different stripes or adaptive bases
    /// can observe mutations at different instants.
    pub fn len(&self) -> usize {
        if let Some(stripes) = &self.counter_stripes {
            let sum: i64 = stripes
                .iter()
                .map(|s| s.item_delta.load(AtomicOrdering::Relaxed))
                .sum();
            return sum.max(0) as usize;
        }
        match &self.storage {
            EtsStorage::Set(shards) => shards.iter().map(|s| s.read().unwrap().len).sum(),
            EtsStorage::OrderedSet(store) => store.read().unwrap().len(),
            EtsStorage::OrderedCatree(tree) => {
                let mut total = 0usize;
                tree.visit_all_bases(self.atoms.as_deref(), |st| total += st.len());
                total
            }
            EtsStorage::Bag { shards, .. } => {
                shards.iter().map(|s| s.read().unwrap().row_count).sum()
            }
        }
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Probes a Set for an immediate element. A poisoned shard lock or
    /// an element requiring materialization leaves the caller to its slow path.
    #[inline(never)]
    pub fn lookup_small_or_atom_probe(&self, key: RawWord, pos_1based: usize) -> Option<RawWord> {
        if key.is_direct_ptr() || (key.0 & TAG_MASK) == TAG_OVERFLOW || pos_1based == 0 {
            return None;
        }
        let EtsStorage::Set(shards) = &self.storage else {
            return None;
        };
        let hash = key.phash2_mix32() as u64;
        let shard = shards.get((hash as usize) & self.shard_mask)?;
        let guard = shard.read().ok()?;
        guard.lookup_imm_by_hash(key, hash, pos_1based)
    }

    /// Tries an in-place small-integer update in a Set. The caller can use
    /// the general update path when the probe returns `None`.
    #[inline(never)]
    pub fn update_counter_small_probe(
        &self,
        key: RawWord,
        pos_1based: usize,
        incr: i64,
    ) -> Option<RawWord> {
        if key.is_direct_ptr()
            || (key.0 & TAG_MASK) == TAG_OVERFLOW
            || pos_1based == 0
            || pos_1based == self.keypos_1based
        {
            return None;
        }
        let EtsStorage::Set(shards) = &self.storage else {
            return None;
        };
        let hash = key.phash2_mix32() as u64;
        let shard = shards.get((hash as usize) & self.shard_mask)?;
        let mut guard = shard.write().ok()?;
        guard.update_counter_small_in_place(key, hash, pos_1based, incr)
    }

    // Checks the root header, span, and key position. Detachment resolves the
    // remaining graph.
    fn tuple_object<'a>(
        &self,
        heap: &'a HeapMut<'_>,
        tuple_root: RawWord,
    ) -> Result<&'a [RawWord], HeapErr> {
        let tail = heap
            .object_tail(tuple_root, TAG_TUPLE)
            .ok_or(HeapErr::BadArg)?;
        let hdr = tail.first().ok_or(HeapErr::BadArg)?;
        let arity = RawWord::header_payload(hdr.0);
        if (hdr.0 & HDR_SUBTAG_MASK) != HDR_TUPLE || self.keypos_1based > arity {
            return Err(HeapErr::BadArg);
        }
        tail.get(..=arity).ok_or(HeapErr::BadArg)
    }

    fn tuple_key(&self, heap: &HeapMut<'_>, tuple_root: RawWord) -> Result<RawWord, HeapErr> {
        Ok(self.tuple_object(heap, tuple_root)?[self.keypos_1based])
    }

    pub fn insert(&self, owner: &mut RegionOwner, tuple_root: RawWord) -> Result<(), HeapErr> {
        let mut res = Err(HeapErr::BadArg);
        let _ = owner.with_heap_mut(|heap| {
            res = self.insert_in_heap(heap, tuple_root);
        });
        res
    }

    /// Inserts `tuple_root` (supporting `TAG_OVERFLOW` and arbitrary compound keys) into the table.
    pub fn insert_in_heap(
        &self,
        heap: &mut HeapMut<'_>,
        tuple_root: RawWord,
    ) -> Result<(), HeapErr> {
        let obj = self.tuple_object(heap, tuple_root)?;
        let heap_key = obj[self.keypos_1based];
        if obj[1..].iter().all(|&w| is_immediate_word(w)) {
            let key_word = heap_key;
            let retired = match &self.storage {
                EtsStorage::Set(shards) => {
                    let hash = key_word.phash2_mix32() as u64;
                    let shard_idx = (hash as usize) & self.shard_mask;
                    let mut guard = shards[shard_idx].write().unwrap();
                    let fixed = self.is_fixed();
                    let (di, dw, retired) =
                        guard.upsert_flat_immediate_tuple(hash, key_word, obj, fixed);
                    self.record_deltas(di, dw);
                    retired
                }
                EtsStorage::OrderedSet(store) => {
                    let atoms = self.atoms.as_deref();
                    let mut guard = store.write().unwrap();
                    let (di, dw, retired) =
                        guard.upsert_flat_immediate_tuple(heap, key_word, obj, atoms);
                    self.record_deltas(di, dw);
                    retired
                }
                EtsStorage::OrderedCatree(tree) => {
                    let atoms = self.atoms.as_deref();
                    tree.with_write_base(&*heap, key_word, atoms, |st| {
                        let (di, dw, retired) =
                            st.upsert_flat_immediate_tuple(heap, key_word, obj, atoms);
                        self.record_deltas(di, dw);
                        retired
                    })
                }
                EtsStorage::Bag { shards, dedup_rows } => {
                    let hash = key_word.phash2_mix32() as u64;
                    let shard_idx = (hash as usize) & self.shard_mask;
                    let row = DetachedRow::from_flat_immediate_tuple(obj, SPACE_DETACHED);
                    let mut guard = shards[shard_idx].write().unwrap();
                    let fixed = self.is_fixed();
                    let (di, dw, retired) = guard.insert_row(
                        hash,
                        key_word,
                        row,
                        *dedup_rows,
                        self.atoms.as_deref(),
                        fixed,
                    );
                    self.record_deltas(di, dw);
                    retired
                }
            };
            drop(retired);
            return Ok(());
        }

        let row = DetachedRow::from_heap_mut(heap, tuple_root)?;
        let key_word = row
            .root_tuple_element_1based(self.keypos_1based)
            .ok_or(HeapErr::BadArg)?;
        let atoms = self.atoms.as_deref();
        let funs = atoms.and_then(AtomTable::fun_table);
        let retired = match &self.storage {
            EtsStorage::Set(shards) => {
                let hash = hash_term_exact(&row, key_word, funs);
                let shard_idx = (hash as usize) & self.shard_mask;
                let mut guard = shards[shard_idx].write().unwrap();
                let fixed = self.is_fixed();
                let (di, dw, retired) = guard.insert_row(hash, key_word, row, atoms, fixed);
                self.record_deltas(di, dw);
                retired
            }
            EtsStorage::OrderedSet(store) => {
                let mut guard = store.write().unwrap();
                let (ins, dw, retired) = guard.insert_delta(OrderedEntry { key_word, row }, atoms);
                self.record_deltas(i64::from(ins), dw);
                retired
            }
            EtsStorage::OrderedCatree(tree) => {
                tree.with_write_base(&*heap, heap_key, atoms, |st| {
                    let (ins, dw, retired) = st.insert_delta(OrderedEntry { key_word, row }, atoms);
                    self.record_deltas(i64::from(ins), dw);
                    retired
                })
            }
            EtsStorage::Bag { shards, dedup_rows } => {
                let hash = hash_term_exact(&row, key_word, funs);
                let shard_idx = (hash as usize) & self.shard_mask;
                let mut guard = shards[shard_idx].write().unwrap();
                let fixed = self.is_fixed();
                let (di, dw, retired) =
                    guard.insert_row(hash, key_word, row, *dedup_rows, atoms, fixed);
                self.record_deltas(di, dw);
                retired
            }
        };
        drop(retired);
        Ok(())
    }

    /// Inserts the tuple only if its key is absent (`ets:insert_new/2`).
    pub fn insert_new_in_heap(
        &self,
        heap: &mut HeapMut<'_>,
        tuple_root: RawWord,
    ) -> Result<bool, HeapErr> {
        let heap_key = self.tuple_key(heap, tuple_root)?;
        let atoms = self.atoms.as_deref();
        let detach = |heap: &mut HeapMut<'_>| {
            let row = DetachedRow::from_heap_mut(heap, tuple_root)?;
            let key_word = row
                .root_tuple_element_1based(self.keypos_1based)
                .ok_or(HeapErr::BadArg)?;
            Ok::<_, HeapErr>((key_word, row))
        };
        let insert_ordered = |store: &mut OrderedSetStore, heap: &mut HeapMut<'_>| {
            if store.get(&*heap, heap_key, atoms).is_some() {
                return Ok(false);
            }
            let (key_word, row) = detach(heap)?;
            let (inserted, dw, retired) = store.insert_delta(OrderedEntry { key_word, row }, atoms);
            debug_assert!(inserted && retired.is_none());
            self.record_deltas(1, dw);
            Ok(true)
        };
        let hash_key = |heap: &HeapMut<'_>| {
            hash_term_exact(heap, heap_key, atoms.and_then(AtomTable::fun_table))
        };
        match &self.storage {
            EtsStorage::Set(shards) => {
                let hash = hash_key(heap);
                let mut guard = shards[(hash as usize) & self.shard_mask].write().unwrap();
                if guard
                    .find_slot_index(&*heap, heap_key, hash, atoms)
                    .is_some()
                {
                    return Ok(false);
                }
                let (key_word, row) = detach(heap)?;
                let fixed = self.is_fixed();
                let (di, dw, retired) = guard.insert_row(hash, key_word, row, atoms, fixed);
                debug_assert!(retired.is_none());
                self.record_deltas(di, dw);
                Ok(true)
            }
            EtsStorage::OrderedSet(store) => insert_ordered(&mut store.write().unwrap(), heap),
            EtsStorage::OrderedCatree(tree) => {
                tree.with_write_base_in_heap(heap, heap_key, atoms, insert_ordered)
            }
            EtsStorage::Bag { shards, dedup_rows } => {
                let hash = hash_key(heap);
                let mut guard = shards[(hash as usize) & self.shard_mask].write().unwrap();
                if guard
                    .find_slot_index(&*heap, heap_key, hash, atoms)
                    .is_some()
                {
                    return Ok(false);
                }
                let (key_word, row) = detach(heap)?;
                let fixed = self.is_fixed();
                let (di, dw, retired) =
                    guard.insert_row(hash, key_word, row, *dedup_rows, atoms, fixed);
                debug_assert!(retired.is_none());
                self.record_deltas(di, dw);
                Ok(true)
            }
        }
    }

    /// Inserts a slice of tuple roots atomically across stripes (`ets:insert(Tab, [T1, T2, ...])`),
    /// acquiring deduplicated target shard write locks in strictly ascending index order (`s0 < s1 < ... < sk`).
    /// Preparation can freeze a source binary before any rows are published.
    pub fn insert_many_in_heap(
        &self,
        heap: &mut HeapMut<'_>,
        tuple_roots: &[RawWord],
    ) -> Result<(), HeapErr> {
        if tuple_roots.is_empty() {
            return Ok(());
        }
        if tuple_roots.len() == 1 {
            return self.insert_in_heap(heap, tuple_roots[0]);
        }
        for &r in tuple_roots {
            self.tuple_key(heap, r)?;
        }
        let mut retired = Vec::new();
        let mut prepared = Vec::with_capacity(tuple_roots.len());
        for &r in tuple_roots {
            let row = DetachedRow::from_heap_mut(heap, r)?;
            let key_word = row
                .root_tuple_element_1based(self.keypos_1based)
                .ok_or(HeapErr::BadArg)?;
            prepared.push((key_word, row));
        }

        let atoms = self.atoms.as_deref();
        let funs = atoms.and_then(AtomTable::fun_table);
        match &self.storage {
            EtsStorage::Set(shards) => {
                let mut hashed = Vec::with_capacity(prepared.len());
                let mut shard_order = Vec::with_capacity(prepared.len());
                for (key_word, row) in prepared {
                    let hash = hash_term_exact(&row, key_word, funs);
                    let s_idx = (hash as usize) & self.shard_mask;
                    shard_order.push(s_idx);
                    hashed.push((s_idx, hash, key_word, row));
                }
                shard_order.sort_unstable();
                shard_order.dedup();
                let mut guards: Vec<(usize, std::sync::RwLockWriteGuard<'_, SetShard>)> =
                    Vec::with_capacity(shard_order.len());
                for &s_idx in &shard_order {
                    guards.push((s_idx, shards[s_idx].write().unwrap()));
                }
                let fixed = self.is_fixed();
                let mut total_di = 0i64;
                let mut total_dw = 0i64;
                for (s_idx, hash, key_word, row) in hashed {
                    let pos = shard_order.binary_search(&s_idx).unwrap();
                    let (di, dw, old) = guards[pos].1.insert_row(hash, key_word, row, atoms, fixed);
                    retired.extend(old);
                    total_di += di;
                    total_dw += dw;
                }
                if total_di != 0 || total_dw != 0 {
                    self.record_deltas(total_di, total_dw);
                }
            }
            EtsStorage::Bag { shards, dedup_rows } => {
                let mut hashed = Vec::with_capacity(prepared.len());
                let mut shard_order = Vec::with_capacity(prepared.len());
                for (key_word, row) in prepared {
                    let hash = hash_term_exact(&row, key_word, funs);
                    let s_idx = (hash as usize) & self.shard_mask;
                    shard_order.push(s_idx);
                    hashed.push((s_idx, hash, key_word, row));
                }
                shard_order.sort_unstable();
                shard_order.dedup();
                let mut guards: Vec<(usize, std::sync::RwLockWriteGuard<'_, BagShard>)> =
                    Vec::with_capacity(shard_order.len());
                for &s_idx in &shard_order {
                    guards.push((s_idx, shards[s_idx].write().unwrap()));
                }
                let fixed = self.is_fixed();
                let mut total_di = 0i64;
                let mut total_dw = 0i64;
                for (s_idx, hash, key_word, row) in hashed {
                    let pos = shard_order.binary_search(&s_idx).unwrap();
                    let (di, dw, old) =
                        guards[pos]
                            .1
                            .insert_row(hash, key_word, row, *dedup_rows, atoms, fixed);
                    retired.extend(old);
                    total_di += di;
                    total_dw += dw;
                }
                if total_di != 0 || total_dw != 0 {
                    self.record_deltas(total_di, total_dw);
                }
            }
            EtsStorage::OrderedSet(store) => {
                let mut guard = store.write().unwrap();
                let mut total_di = 0i64;
                let mut total_dw = 0i64;
                for (key_word, row) in prepared {
                    let (ins, dw, old) = guard.insert_delta(OrderedEntry { key_word, row }, atoms);
                    retired.extend(old);
                    total_di += i64::from(ins);
                    total_dw += dw;
                }
                if total_di != 0 || total_dw != 0 {
                    self.record_deltas(total_di, total_dw);
                }
            }
            EtsStorage::OrderedCatree(tree) => {
                tree.write_exclusive(|topo| {
                    let mut total_di = 0i64;
                    let mut total_dw = 0i64;
                    for (key_word, row) in prepared {
                        let (_, base) = topo.route_to_base(&row, key_word, atoms);
                        let mut guard = base.lock.0.write().unwrap();
                        let (ins, dw, old) = guard
                            .store
                            .insert_delta(OrderedEntry { key_word, row }, atoms);
                        retired.extend(old);
                        total_di += i64::from(ins);
                        total_dw += dw;
                    }
                    if total_di != 0 || total_dw != 0 {
                        self.record_deltas(total_di, total_dw);
                    }
                });
            }
        }
        Ok(())
    }

    /// Inserts a slice of tuple roots only if none of their keys already exist in the table
    /// (`ets:insert_new(Tab, [T1, T2, ...])`), holding deduplicated target shard write locks in
    /// strictly ascending index order (`s0 < s1 < ... < sk`) across both the check and insert phases.
    pub fn insert_new_many_in_heap(
        &self,
        heap: &mut HeapMut<'_>,
        tuple_roots: &[RawWord],
    ) -> Result<bool, HeapErr> {
        if tuple_roots.is_empty() {
            return Ok(true);
        }
        if tuple_roots.len() == 1 {
            return self.insert_new_in_heap(heap, tuple_roots[0]);
        }
        for &r in tuple_roots {
            self.tuple_key(heap, r)?;
        }
        let mut retired = Vec::new();
        let mut prepared = Vec::with_capacity(tuple_roots.len());
        for &r in tuple_roots {
            let row = DetachedRow::from_heap_mut(heap, r)?;
            let key_word = row
                .root_tuple_element_1based(self.keypos_1based)
                .ok_or(HeapErr::BadArg)?;
            prepared.push((key_word, row));
        }

        let atoms = self.atoms.as_deref();
        let funs = atoms.and_then(AtomTable::fun_table);
        match &self.storage {
            EtsStorage::Set(shards) => {
                let mut hashed = Vec::with_capacity(prepared.len());
                let mut shard_order = Vec::with_capacity(prepared.len());
                for (key_word, row) in prepared {
                    let hash = hash_term_exact(&row, key_word, funs);
                    let s_idx = (hash as usize) & self.shard_mask;
                    shard_order.push(s_idx);
                    hashed.push((s_idx, hash, key_word, row));
                }
                shard_order.sort_unstable();
                shard_order.dedup();
                let mut guards: Vec<(usize, std::sync::RwLockWriteGuard<'_, SetShard>)> =
                    Vec::with_capacity(shard_order.len());
                for &s_idx in &shard_order {
                    guards.push((s_idx, shards[s_idx].write().unwrap()));
                }
                for &(s_idx, hash, key_word, ref row) in &hashed {
                    let pos = shard_order.binary_search(&s_idx).unwrap();
                    if guards[pos]
                        .1
                        .find_slot_index(row, key_word, hash, atoms)
                        .is_some()
                    {
                        return Ok(false);
                    }
                }
                let fixed = self.is_fixed();
                let mut total_di = 0i64;
                let mut total_dw = 0i64;
                for (s_idx, hash, key_word, row) in hashed {
                    let pos = shard_order.binary_search(&s_idx).unwrap();
                    let (di, dw, old) = guards[pos].1.insert_row(hash, key_word, row, atoms, fixed);
                    retired.extend(old);
                    total_di += di;
                    total_dw += dw;
                }
                if total_di != 0 || total_dw != 0 {
                    self.record_deltas(total_di, total_dw);
                }
                Ok(true)
            }
            EtsStorage::Bag { shards, dedup_rows } => {
                let mut hashed = Vec::with_capacity(prepared.len());
                let mut shard_order = Vec::with_capacity(prepared.len());
                for (key_word, row) in prepared {
                    let hash = hash_term_exact(&row, key_word, funs);
                    let s_idx = (hash as usize) & self.shard_mask;
                    shard_order.push(s_idx);
                    hashed.push((s_idx, hash, key_word, row));
                }
                shard_order.sort_unstable();
                shard_order.dedup();
                let mut guards: Vec<(usize, std::sync::RwLockWriteGuard<'_, BagShard>)> =
                    Vec::with_capacity(shard_order.len());
                for &s_idx in &shard_order {
                    guards.push((s_idx, shards[s_idx].write().unwrap()));
                }
                for &(s_idx, hash, key_word, ref row) in &hashed {
                    let pos = shard_order.binary_search(&s_idx).unwrap();
                    if guards[pos]
                        .1
                        .find_slot_index(row, key_word, hash, atoms)
                        .is_some()
                    {
                        return Ok(false);
                    }
                }
                let fixed = self.is_fixed();
                let mut total_di = 0i64;
                let mut total_dw = 0i64;
                for (s_idx, hash, key_word, row) in hashed {
                    let pos = shard_order.binary_search(&s_idx).unwrap();
                    let (di, dw, old) =
                        guards[pos]
                            .1
                            .insert_row(hash, key_word, row, *dedup_rows, atoms, fixed);
                    retired.extend(old);
                    total_di += di;
                    total_dw += dw;
                }
                if total_di != 0 || total_dw != 0 {
                    self.record_deltas(total_di, total_dw);
                }
                Ok(true)
            }
            EtsStorage::OrderedSet(store) => {
                let atoms = self.atoms.as_deref();
                let mut guard = store.write().unwrap();
                for &(key_word, ref row) in &prepared {
                    if guard.get(row, key_word, atoms).is_some() {
                        return Ok(false);
                    }
                }
                let mut total_di = 0i64;
                let mut total_dw = 0i64;
                for (key_word, row) in prepared {
                    let (ins, dw, old) = guard.insert_delta(OrderedEntry { key_word, row }, atoms);
                    retired.extend(old);
                    total_di += i64::from(ins);
                    total_dw += dw;
                }
                if total_di != 0 || total_dw != 0 {
                    self.record_deltas(total_di, total_dw);
                }
                Ok(true)
            }
            EtsStorage::OrderedCatree(tree) => {
                let atoms = self.atoms.as_deref();
                let inserted = tree.write_exclusive(|topo| {
                    for &(key_word, ref row) in &prepared {
                        let (_, base) = topo.route_to_base(row, key_word, atoms);
                        let guard = base.lock.0.read().unwrap();
                        if guard.store.get(row, key_word, atoms).is_some() {
                            return false;
                        }
                    }
                    let mut total_di = 0i64;
                    let mut total_dw = 0i64;
                    for (key_word, row) in prepared {
                        let (_, base) = topo.route_to_base(&row, key_word, atoms);
                        let mut guard = base.lock.0.write().unwrap();
                        let (ins, dw, old) = guard
                            .store
                            .insert_delta(OrderedEntry { key_word, row }, atoms);
                        retired.extend(old);
                        total_di += i64::from(ins);
                        total_dw += dw;
                    }
                    if total_di != 0 || total_dw != 0 {
                        self.record_deltas(total_di, total_dw);
                    }
                    true
                });
                Ok(inserted)
            }
        }
    }

    pub fn member_in_heap(&self, heap: &HeapMut<'_>, key: RawWord) -> bool {
        let atoms = self.atoms.as_deref();
        let funs = atoms.and_then(AtomTable::fun_table);
        match &self.storage {
            EtsStorage::Set(shards) => {
                let hash = hash_term_exact(heap, key, funs);
                let guard = shards[(hash as usize) & self.shard_mask].read().unwrap();
                guard.find_slot_index(heap, key, hash, atoms).is_some()
            }
            EtsStorage::OrderedSet(store) => {
                let guard = store.read().unwrap();
                guard.get(heap, key, atoms).is_some()
            }
            EtsStorage::OrderedCatree(tree) => {
                tree.with_read_base(heap, key, atoms, |st| st.get(heap, key, atoms).is_some())
            }
            EtsStorage::Bag { shards, .. } => {
                let hash = hash_term_exact(heap, key, funs);
                let guard = shards[(hash as usize) & self.shard_mask].read().unwrap();
                guard.find_slot_index(heap, key, hash, atoms).is_some()
            }
        }
    }

    /// OTP `ets:lookup(Tab, Key)` — returns `[Row, ...]` or `[]`.
    pub fn lookup_in_heap(&self, heap: &mut HeapMut<'_>, key: RawWord) -> RawWord {
        let atoms = self.atoms.as_deref();
        let funs = atoms.and_then(AtomTable::fun_table);
        match &self.storage {
            EtsStorage::Set(shards) => {
                let hash = hash_term_exact(&*heap, key, funs);
                let guard = shards[(hash as usize) & self.shard_mask].read().unwrap();
                let Some(idx) = guard.find_slot_index(&*heap, key, hash, atoms) else {
                    return RawWord::nil();
                };
                let Some(SetSlot::Occupied(entry)) = guard.slot_at(idx) else {
                    return RawWord::nil();
                };
                copy_single_row_as_list(&entry.row, heap)
            }
            EtsStorage::OrderedSet(store) => {
                let guard = store.read().unwrap();
                let Some(entry) = guard.get(&*heap, key, atoms) else {
                    return RawWord::nil();
                };
                copy_single_row_as_list(&entry.row, heap)
            }
            EtsStorage::OrderedCatree(tree) => {
                tree.with_read_base_in_heap(heap, key, atoms, |st, heap| {
                    let Some(entry) = st.get(&*heap, key, atoms) else {
                        return RawWord::nil();
                    };
                    copy_single_row_as_list(&entry.row, heap)
                })
            }
            EtsStorage::Bag { shards, .. } => {
                let hash = hash_term_exact(&*heap, key, funs);
                let guard = shards[(hash as usize) & self.shard_mask].read().unwrap();
                let Some(idx) = guard.find_slot_index(&*heap, key, hash, atoms) else {
                    return RawWord::nil();
                };
                let Some(BagSlot::Occupied(entry)) = guard.slot_at(idx) else {
                    return RawWord::nil();
                };
                let mut acc = RawWord::nil();
                for row in entry.rows.iter().rev() {
                    let copied = row.copy_to_heap(heap, row.root);
                    acc = heap.alloc_cons(copied, acc);
                }
                acc
            }
        }
    }

    /// OTP `ets:lookup_element(Tab, Key, Pos)`: returns element for `Set`/`OrderedSet`,
    /// or list of elements in insertion order for `Bag`/`DuplicateBag`.
    ///
    /// A missing key and an out-of-range `Pos` on a found row both return
    /// `HeapErr::BadArg`, as does `Pos == 0`.
    pub fn lookup_element_in_heap(
        &self,
        heap: &mut HeapMut<'_>,
        key: RawWord,
        pos_1based: usize,
    ) -> Result<RawWord, HeapErr> {
        if pos_1based == 0 {
            return Err(HeapErr::BadArg);
        }
        let atoms = self.atoms.as_deref();
        let funs = atoms.and_then(AtomTable::fun_table);
        match &self.storage {
            EtsStorage::Set(shards) => {
                let hash = hash_term_exact(&*heap, key, funs);
                let guard = shards[(hash as usize) & self.shard_mask].read().unwrap();
                let idx = guard
                    .find_slot_index(&*heap, key, hash, atoms)
                    .ok_or(HeapErr::BadArg)?;
                let Some(SetSlot::Occupied(entry)) = guard.slot_at(idx) else {
                    return Err(HeapErr::BadArg);
                };
                copy_row_element_to_heap(&entry.row, pos_1based, heap)
            }
            EtsStorage::OrderedSet(store) => {
                let guard = store.read().unwrap();
                let entry = guard.get(&*heap, key, atoms).ok_or(HeapErr::BadArg)?;
                copy_row_element_to_heap(&entry.row, pos_1based, heap)
            }
            EtsStorage::OrderedCatree(tree) => {
                tree.with_read_base_in_heap(heap, key, atoms, |st, heap| {
                    let entry = st.get(&*heap, key, atoms).ok_or(HeapErr::BadArg)?;
                    copy_row_element_to_heap(&entry.row, pos_1based, heap)
                })
            }
            EtsStorage::Bag { shards, .. } => {
                let hash = hash_term_exact(&*heap, key, funs);
                let guard = shards[(hash as usize) & self.shard_mask].read().unwrap();
                let idx = guard
                    .find_slot_index(&*heap, key, hash, atoms)
                    .ok_or(HeapErr::BadArg)?;
                let Some(BagSlot::Occupied(entry)) = guard.slot_at(idx) else {
                    return Err(HeapErr::BadArg);
                };
                copy_bag_elements_to_heap(&entry.rows, pos_1based, heap)
            }
        }
    }

    /// Single-probe `ets:lookup_element(Tab, Key, Pos, Default)` (OTP 26+/29).
    ///
    /// A missing key yields `Ok(default_val)`, while `Pos == 0` or an out-of-range
    /// `Pos` on a found row still returns `HeapErr::BadArg`.
    pub fn lookup_element_default_in_heap(
        &self,
        heap: &mut HeapMut<'_>,
        key: RawWord,
        pos_1based: usize,
        default_val: RawWord,
    ) -> Result<RawWord, HeapErr> {
        if pos_1based == 0 {
            return Err(HeapErr::BadArg);
        }
        let atoms = self.atoms.as_deref();
        let funs = atoms.and_then(AtomTable::fun_table);
        match &self.storage {
            EtsStorage::Set(shards) => {
                let hash = hash_term_exact(&*heap, key, funs);
                let guard = shards[(hash as usize) & self.shard_mask].read().unwrap();
                let Some(idx) = guard.find_slot_index(&*heap, key, hash, atoms) else {
                    return Ok(default_val);
                };
                let Some(SetSlot::Occupied(entry)) = guard.slot_at(idx) else {
                    return Ok(default_val);
                };
                copy_row_element_to_heap(&entry.row, pos_1based, heap)
            }
            EtsStorage::OrderedSet(store) => {
                let guard = store.read().unwrap();
                let Some(entry) = guard.get(&*heap, key, atoms) else {
                    return Ok(default_val);
                };
                copy_row_element_to_heap(&entry.row, pos_1based, heap)
            }
            EtsStorage::OrderedCatree(tree) => {
                tree.with_read_base_in_heap(heap, key, atoms, |st, heap| {
                    let Some(entry) = st.get(&*heap, key, atoms) else {
                        return Ok(default_val);
                    };
                    copy_row_element_to_heap(&entry.row, pos_1based, heap)
                })
            }
            EtsStorage::Bag { shards, .. } => {
                let hash = hash_term_exact(&*heap, key, funs);
                let guard = shards[(hash as usize) & self.shard_mask].read().unwrap();
                let Some(idx) = guard.find_slot_index(&*heap, key, hash, atoms) else {
                    return Ok(default_val);
                };
                let Some(BagSlot::Occupied(entry)) = guard.slot_at(idx) else {
                    return Ok(default_val);
                };
                copy_bag_elements_to_heap(&entry.rows, pos_1based, heap)
            }
        }
    }

    /// OTP `ets:take(Tab, Key)` — removes and returns `[Row, ...]` or `[]`.
    pub fn take_in_heap(&self, heap: &mut HeapMut<'_>, key: RawWord) -> RawWord {
        let atoms = self.atoms.as_deref();
        let funs = atoms.and_then(AtomTable::fun_table);
        match &self.storage {
            EtsStorage::Set(shards) => {
                let hash = hash_term_exact(&*heap, key, funs);
                let mut guard = shards[(hash as usize) & self.shard_mask].write().unwrap();
                let Some(idx) = guard.find_slot_index(&*heap, key, hash, atoms) else {
                    return RawWord::nil();
                };
                let fixed = self.is_fixed();
                let Some(row) = guard.remove_at(idx, fixed) else {
                    return RawWord::nil();
                };
                self.record_deltas(-1, -(row.words.len() as i64));
                if fixed {
                    self.note_kept(1);
                }
                drop(guard);
                copy_single_row_as_list(&row, heap)
            }
            EtsStorage::OrderedSet(store) => {
                let mut guard = store.write().unwrap();
                let Some(entry) = guard.remove(&*heap, key, atoms) else {
                    return RawWord::nil();
                };
                self.record_deltas(-1, -(entry.row.words.len() as i64));
                if self.is_fixed() {
                    self.note_kept(1);
                }
                drop(guard);
                copy_single_row_as_list(&entry.row, heap)
            }
            EtsStorage::OrderedCatree(tree) => {
                let removed = tree.with_write_base(&*heap, key, atoms, |st| {
                    let rem = st.remove(&*heap, key, atoms);
                    if let Some(e) = &rem {
                        self.record_deltas(-1, -(e.row.words.len() as i64));
                        if self.is_fixed() {
                            self.note_kept(1);
                        }
                    }
                    rem
                });
                let Some(entry) = removed else {
                    return RawWord::nil();
                };
                copy_single_row_as_list(&entry.row, heap)
            }
            EtsStorage::Bag { shards, .. } => {
                let hash = hash_term_exact(&*heap, key, funs);
                let mut guard = shards[(hash as usize) & self.shard_mask].write().unwrap();
                let Some(idx) = guard.find_slot_index(&*heap, key, hash, atoms) else {
                    return RawWord::nil();
                };
                let fixed = self.is_fixed();
                let Some((rows, words)) = guard.remove_bucket_at(idx, fixed) else {
                    return RawWord::nil();
                };
                let n = rows.len();
                self.record_deltas(-(n as i64), -(words as i64));
                if fixed && n > 0 {
                    self.note_kept(n);
                }
                drop(guard);
                let mut acc = RawWord::nil();
                for row in rows.iter().rev() {
                    let copied = row.copy_to_heap(heap, row.root);
                    acc = heap.alloc_cons(copied, acc);
                }
                acc
            }
        }
    }

    /// OTP `ets:delete(Tab, Key)`.
    pub fn delete_key_in_heap(&self, heap: &HeapMut<'_>, key: RawWord) -> bool {
        let atoms = self.atoms.as_deref();
        let funs = atoms.and_then(AtomTable::fun_table);
        match &self.storage {
            EtsStorage::Set(shards) => {
                let hash = hash_term_exact(heap, key, funs);
                let mut guard = shards[(hash as usize) & self.shard_mask].write().unwrap();
                let fixed = self.is_fixed();
                if let Some(idx) = guard.find_slot_index(heap, key, hash, atoms)
                    && let Some(row) = guard.remove_at(idx, fixed)
                {
                    self.record_deltas(-1, -(row.words.len() as i64));
                    if fixed {
                        self.note_kept(1);
                    }
                    drop(guard);
                    true
                } else {
                    false
                }
            }
            EtsStorage::OrderedSet(store) => {
                let mut guard = store.write().unwrap();
                if let Some(entry) = guard.remove(heap, key, atoms) {
                    self.record_deltas(-1, -(entry.row.words.len() as i64));
                    if self.is_fixed() {
                        self.note_kept(1);
                    }
                    drop(guard);
                    true
                } else {
                    false
                }
            }
            EtsStorage::OrderedCatree(tree) => tree
                .with_write_base(heap, key, atoms, |st| {
                    let removed = st.remove(heap, key, atoms);
                    if let Some(entry) = &removed {
                        self.record_deltas(-1, -(entry.row.words.len() as i64));
                        if self.is_fixed() {
                            self.note_kept(1);
                        }
                    }
                    removed
                })
                .is_some(),
            EtsStorage::Bag { shards, .. } => {
                let hash = hash_term_exact(heap, key, funs);
                let mut guard = shards[(hash as usize) & self.shard_mask].write().unwrap();
                let fixed = self.is_fixed();
                if let Some(idx) = guard.find_slot_index(heap, key, hash, atoms)
                    && let Some((rows, words)) = guard.remove_bucket_at(idx, fixed)
                {
                    let n = rows.len();
                    self.record_deltas(-(n as i64), -(words as i64));
                    if fixed && n > 0 {
                        self.note_kept(n);
                    }
                    drop(guard);
                    true
                } else {
                    false
                }
            }
        }
    }

    /// OTP `ets:delete_object(Tab, Object)`. Returns number of deleted row instances.
    pub fn delete_object_in_heap(
        &self,
        heap: &HeapMut<'_>,
        tuple_root: RawWord,
    ) -> Result<usize, HeapErr> {
        let key = self.tuple_key(heap, tuple_root)?;
        let atoms = self.atoms.as_deref();
        let funs = atoms.and_then(AtomTable::fun_table);
        match &self.storage {
            EtsStorage::Set(shards) => {
                let hash = hash_term_exact(heap, key, funs);
                let mut guard = shards[(hash as usize) & self.shard_mask].write().unwrap();
                let fixed = self.is_fixed();
                if let Some(idx) = guard.find_slot_index(heap, key, hash, atoms)
                    && let Some(SetSlot::Occupied(entry)) = guard.slot_at(idx)
                    && term_eq_exact_cross(&entry.row, entry.row.root, heap, tuple_root, atoms)
                    && let Some(row) = guard.remove_at(idx, fixed)
                {
                    self.record_deltas(-1, -(row.words.len() as i64));
                    if fixed {
                        self.note_kept(1);
                    }
                    drop(guard);
                    return Ok(1);
                }
                Ok(0)
            }
            EtsStorage::OrderedSet(store) => {
                let mut guard = store.write().unwrap();
                if let Some(entry) = guard.remove_if(heap, key, atoms, |entry| {
                    term_eq_exact_cross(&entry.row, entry.row.root, heap, tuple_root, atoms)
                }) {
                    self.record_deltas(-1, -(entry.row.words.len() as i64));
                    if self.is_fixed() {
                        self.note_kept(1);
                    }
                    drop(guard);
                    return Ok(1);
                }
                Ok(0)
            }
            EtsStorage::OrderedCatree(tree) => {
                let deleted = tree.with_write_base(heap, key, atoms, |st| {
                    let removed = st.remove_if(heap, key, atoms, |entry| {
                        term_eq_exact_cross(&entry.row, entry.row.root, heap, tuple_root, atoms)
                    });
                    if let Some(entry) = &removed {
                        self.record_deltas(-1, -(entry.row.words.len() as i64));
                        if self.is_fixed() {
                            self.note_kept(1);
                        }
                    }
                    removed
                });
                Ok(usize::from(deleted.is_some()))
            }
            EtsStorage::Bag { shards, .. } => {
                let hash = hash_term_exact(heap, key, funs);
                let mut guard = shards[(hash as usize) & self.shard_mask].write().unwrap();
                let Some(idx) = guard.find_slot_index(heap, key, hash, atoms) else {
                    return Ok(0);
                };
                let fixed = self.is_fixed();
                let mut retired = Vec::new();
                let (removed, removed_words) = guard.retain_rows_at(
                    idx,
                    self.keypos_1based,
                    fixed,
                    |r| !term_eq_exact_cross(r, r.root, heap, tuple_root, atoms),
                    &mut retired,
                );
                if removed > 0 {
                    self.record_deltas(-(removed as i64), -(removed_words as i64));
                    if fixed {
                        self.note_kept(removed);
                    }
                }
                drop(guard);
                drop(retired);
                Ok(removed)
            }
        }
    }

    pub fn delete_all_objects(&self) {
        let _ = self.delete_all_objects_counted();
    }

    /// Clears the table under its writer exclusion and returns the number of
    /// removed objects. Retired rows are disposed of after the writers release.
    pub fn delete_all_objects_counted(&self) -> usize {
        match &self.storage {
            EtsStorage::Set(shards) => {
                // Batch inserts acquire their writers in the same order.
                let mut guards: Vec<_> = shards.iter().map(|s| s.write().unwrap()).collect();
                if self.is_fixed() {
                    let mut removed = 0usize;
                    let mut words = 0usize;
                    let mut retired = Vec::new();
                    for g in &mut guards {
                        for idx in 0..g.slot_count() {
                            if let Some(row) = g.remove_at(idx, true) {
                                removed += 1;
                                words += row.words.len();
                                retired.push(row);
                            }
                        }
                    }
                    self.record_deltas(-(removed as i64), -(words as i64));
                    if removed > 0 {
                        self.note_kept(removed);
                    }
                    drop(guards);
                    drop(retired);
                    return removed;
                }
                let retired: Vec<_> = guards
                    .iter_mut()
                    .map(|s| core::mem::take(&mut **s))
                    .collect();
                let removed: usize = retired.iter().map(|s| s.len).sum();
                let words: usize = retired.iter().map(|s| s.word_count).sum();
                self.record_deltas(-(removed as i64), -(words as i64));
                drop(guards);
                drop(retired);
                removed
            }
            EtsStorage::OrderedSet(store) => {
                let mut guard = store.write().unwrap();
                let retired = core::mem::replace(&mut *guard, OrderedSetStore::new());
                let removed = retired.len();
                self.record_deltas(-(removed as i64), -(retired.word_count as i64));
                drop(guard);
                drop(retired);
                removed
            }
            EtsStorage::OrderedCatree(tree) => {
                let (removed, words, retired) = tree.reset_and_count_clear();
                self.record_deltas(-(removed as i64), -(words as i64));
                drop(retired);
                removed
            }
            EtsStorage::Bag { shards, .. } => {
                let mut guards: Vec<_> = shards.iter().map(|s| s.write().unwrap()).collect();
                if self.is_fixed() {
                    let mut removed = 0usize;
                    let mut words = 0usize;
                    let mut retired = Vec::new();
                    for g in &mut guards {
                        for idx in 0..g.slot_count() {
                            if let Some((rows, w)) = g.remove_bucket_at(idx, true) {
                                removed += rows.len();
                                words += w;
                                retired.extend(rows);
                            }
                        }
                    }
                    self.record_deltas(-(removed as i64), -(words as i64));
                    if removed > 0 {
                        self.note_kept(removed);
                    }
                    drop(guards);
                    drop(retired);
                    return removed;
                }
                let retired: Vec<_> = guards
                    .iter_mut()
                    .map(|s| core::mem::take(&mut **s))
                    .collect();
                let removed: usize = retired.iter().map(|s| s.row_count).sum();
                let words: usize = retired.iter().map(|s| s.word_count).sum();
                self.record_deltas(-(removed as i64), -(words as i64));
                drop(guards);
                drop(retired);
                removed
            }
        }
    }

    /// OTP `ets:update_element(Tab, Key, [{Pos, Val}])`: returns `Ok(true)` if key existed,
    /// `Ok(false)` if missing, `Err(BadArg)` on `bag`/`duplicate_bag` or invalid `Pos`.
    pub fn update_element_in_heap(
        &self,
        heap: &mut HeapMut<'_>,
        key: RawWord,
        updates: &[(usize, RawWord)],
    ) -> Result<bool, HeapErr> {
        if matches!(
            self.table_type,
            EtsTableType::Bag | EtsTableType::DuplicateBag
        ) {
            return Err(HeapErr::BadArg);
        }
        for &(pos, _) in updates {
            if pos == 0 || pos == self.keypos_1based {
                return Err(HeapErr::BadArg);
            }
        }
        let (updated, retired) = match &self.storage {
            EtsStorage::Set(shards) => {
                let atoms = self.atoms.as_deref();
                let hash = hash_term_exact(&*heap, key, atoms.and_then(AtomTable::fun_table));
                let mut guard = shards[(hash as usize) & self.shard_mask].write().unwrap();
                let Some(idx) = guard.find_slot_index(&*heap, key, hash, atoms) else {
                    return Ok(false);
                };
                let Some(SetSlot::Occupied(entry)) = guard.slot_at_mut(idx) else {
                    return Ok(false);
                };
                let (dw, retired) = apply_element_updates_on_entry(
                    &mut entry.row,
                    &mut entry.key_word,
                    self.keypos_1based,
                    heap,
                    updates,
                )?;
                guard.word_count = (guard.word_count as isize + dw as isize) as usize;
                self.record_deltas(0, dw);
                (true, retired)
            }
            EtsStorage::OrderedSet(store) => {
                let mut guard = store.write().unwrap();
                let Some(entry) = guard.get_mut(&*heap, key, self.atoms.as_deref()) else {
                    return Ok(false);
                };
                let (dw, retired) = apply_element_updates_on_entry(
                    &mut entry.row,
                    &mut entry.key_word,
                    self.keypos_1based,
                    heap,
                    updates,
                )?;
                guard.word_count = (guard.word_count as isize + dw as isize) as usize;
                self.record_deltas(0, dw);
                (true, retired)
            }
            EtsStorage::OrderedCatree(tree) => {
                let atoms = self.atoms.as_deref();
                tree.with_write_base_in_heap(heap, key, atoms, |st, heap| {
                    let Some(entry) = st.get_mut(&*heap, key, atoms) else {
                        return Ok((false, None));
                    };
                    let (dw, retired) = apply_element_updates_on_entry(
                        &mut entry.row,
                        &mut entry.key_word,
                        self.keypos_1based,
                        heap,
                        updates,
                    )?;
                    st.word_count = (st.word_count as isize + dw as isize) as usize;
                    self.record_deltas(0, dw);
                    Ok::<_, HeapErr>((true, retired))
                })?
            }
            EtsStorage::Bag { .. } => return Err(HeapErr::BadArg),
        };
        drop(retired);
        Ok(updated)
    }

    /// OTP `ets:update_counter(Tab, Key, Op)` — atomic `Small` fast path (`0` `Vec`s, `0` row
    /// reallocations) + seamless `i61 <-> BigInt` promotion/demotion and `{Pos, Incr, Threshold, SetValue}`.
    pub fn update_counter_in_heap(
        &self,
        heap: &mut HeapMut<'_>,
        key: RawWord,
        op: CounterOp,
    ) -> Result<RawWord, HeapErr> {
        if matches!(
            self.table_type,
            EtsTableType::Bag | EtsTableType::DuplicateBag
        ) || op.pos_1based == 0
            || op.pos_1based == self.keypos_1based
        {
            return Err(HeapErr::BadArg);
        }
        if op.threshold.is_none()
            && let Some(incr_i) = op.incr.as_small()
        {
            // One scalar probe per entry point: the Set probe below and the
            // CATree inline update both return the new value directly, and a
            // miss falls straight to the general storage branch, so no path
            // probes the same row twice.
            if !key.is_direct_ptr()
                && (key.0 & TAG_MASK) != TAG_OVERFLOW
                && let Some(res) = self.update_counter_small_probe(key, op.pos_1based, incr_i)
            {
                return Ok(res);
            }
            if let EtsStorage::OrderedCatree(tree) = &self.storage {
                let atoms = self.atoms.as_deref();
                if let Some(res) = tree.with_write_base(&*heap, key, atoms, |st| {
                    let entry = st.get_mut(&*heap, key, atoms)?;
                    let arity = entry.row.root_tuple_arity()?;
                    if op.pos_1based > arity {
                        return None;
                    }
                    let root_idx = entry.row.root.ptr_index();
                    let slot = root_idx.checked_add(op.pos_1based)?;
                    let cur = entry.row.words.get(slot)?.as_small()?;
                    let w = cur.checked_add(incr_i).and_then(RawWord::try_from_i64)?;
                    entry.row.words[slot] = w;
                    Some(w)
                }) {
                    return Ok(res);
                }
            }
        }
        let mut results = self.update_counter_general_in_heap(heap, key, &[op])?;
        Ok(results.pop().unwrap_or(RawWord::small(0)))
    }

    /// Atomic multi-op `ets:update_counter(Tab, Key, [Op, ...])`.
    pub fn update_counter_many_in_heap(
        &self,
        heap: &mut HeapMut<'_>,
        key: RawWord,
        ops: &[CounterOp],
    ) -> Result<Vec<RawWord>, HeapErr> {
        if matches!(
            self.table_type,
            EtsTableType::Bag | EtsTableType::DuplicateBag
        ) || ops.is_empty()
        {
            return Err(HeapErr::BadArg);
        }
        for op in ops {
            if op.pos_1based == 0 || op.pos_1based == self.keypos_1based {
                return Err(HeapErr::BadArg);
            }
        }

        // Fast `Small`-only 1-op path for `Set` without touching `HeapMut`!
        if ops.len() == 1
            && ops[0].threshold.is_none()
            && let Some(incr_i) = ops[0].incr.as_small()
            && let EtsStorage::Set(_) = &self.storage
            && !key.is_direct_ptr()
            && (key.0 & TAG_MASK) != TAG_OVERFLOW
            && let Some(res) = self.update_counter_small_probe(key, ops[0].pos_1based, incr_i)
        {
            return Ok(vec![res]);
        }

        self.update_counter_general_in_heap(heap, key, ops)
    }

    /// The general counter storage branch shared by both `update_counter`
    /// entry points after their (single) scalar probe has missed.
    fn update_counter_general_in_heap(
        &self,
        heap: &mut HeapMut<'_>,
        key: RawWord,
        ops: &[CounterOp],
    ) -> Result<Vec<RawWord>, HeapErr> {
        match &self.storage {
            EtsStorage::Set(shards) => {
                let atoms = self.atoms.as_deref();
                let hash = hash_term_exact(&*heap, key, atoms.and_then(AtomTable::fun_table));
                let mut guard = shards[(hash as usize) & self.shard_mask].write().unwrap();
                let idx = guard
                    .find_slot_index(&*heap, key, hash, atoms)
                    .ok_or(HeapErr::BadArg)?;
                let Some(SetSlot::Occupied(entry)) = guard.slot_at_mut(idx) else {
                    return Err(HeapErr::BadArg);
                };
                let old_w = entry.row.words.len();
                let out = apply_counter_ops_on_row(
                    &mut entry.row,
                    &mut entry.key_word,
                    self.keypos_1based,
                    heap,
                    ops,
                )?;
                let dw = entry.row.words.len() as i64 - old_w as i64;
                if dw != 0 {
                    guard.word_count = (guard.word_count as isize + dw as isize) as usize;
                    self.record_deltas(0, dw);
                }
                Ok(out)
            }
            EtsStorage::OrderedSet(store) => {
                let mut guard = store.write().unwrap();
                let entry = guard
                    .get_mut(&*heap, key, self.atoms.as_deref())
                    .ok_or(HeapErr::BadArg)?;
                let old_w = entry.row.words.len();
                let out = apply_counter_ops_on_row(
                    &mut entry.row,
                    &mut entry.key_word,
                    self.keypos_1based,
                    heap,
                    ops,
                )?;
                let dw = entry.row.words.len() as i64 - old_w as i64;
                if dw != 0 {
                    guard.word_count = (guard.word_count as isize + dw as isize) as usize;
                    self.record_deltas(0, dw);
                }
                Ok(out)
            }
            EtsStorage::OrderedCatree(tree) => {
                let atoms = self.atoms.as_deref();
                tree.with_write_base_in_heap(heap, key, atoms, |st, heap| {
                    let entry = st.get_mut(&*heap, key, atoms).ok_or(HeapErr::BadArg)?;
                    let old_w = entry.row.words.len();
                    let out = apply_counter_ops_on_row(
                        &mut entry.row,
                        &mut entry.key_word,
                        self.keypos_1based,
                        heap,
                        ops,
                    )?;
                    let dw = entry.row.words.len() as i64 - old_w as i64;
                    if dw != 0 {
                        st.word_count = (st.word_count as isize + dw as isize) as usize;
                        self.record_deltas(0, dw);
                    }
                    Ok(out)
                })
            }
            EtsStorage::Bag { .. } => Err(HeapErr::BadArg),
        }
    }

    /// Atomic `ets:update_counter(Tab, Key, Ops, Default)` (`insert_new_or_update`):
    /// under a single shard/store write lock, applies `ops` to the existing row if `key`
    /// is present, or applies `ops` to a detached copy of `default_row` *before* inserting
    /// it if `key` is absent. Never clobbers a concurrent `ets:insert` and never publishes
    /// an un-incremented default row on failure.
    pub fn update_counter_with_default_in_heap(
        &self,
        heap: &mut HeapMut<'_>,
        key: RawWord,
        ops: &[CounterOp],
        default_row: RawWord,
    ) -> Result<Vec<RawWord>, HeapErr> {
        if matches!(
            self.table_type,
            EtsTableType::Bag | EtsTableType::DuplicateBag
        ) {
            return Err(HeapErr::BadArg);
        }
        for op in ops {
            if op.pos_1based == 0 || op.pos_1based == self.keypos_1based {
                return Err(HeapErr::BadArg);
            }
        }
        let atoms = self.atoms.as_deref();
        let funs = atoms.and_then(AtomTable::fun_table);
        let prepare_default =
            |heap: &mut HeapMut<'_>| -> Result<(RawWord, DetachedRow, Vec<RawWord>), HeapErr> {
                let mut row = DetachedRow::from_heap_mut(heap, default_row)?;
                let mut key_word = row
                    .root_tuple_element_1based(self.keypos_1based)
                    .ok_or(HeapErr::BadArg)?;
                let out = if ops.is_empty() {
                    Vec::new()
                } else {
                    apply_counter_ops_on_row(
                        &mut row,
                        &mut key_word,
                        self.keypos_1based,
                        heap,
                        ops,
                    )?
                };
                Ok((key_word, row, out))
            };

        match &self.storage {
            EtsStorage::Set(shards) => {
                let hash = hash_term_exact(&*heap, key, funs);
                let mut guard = shards[(hash as usize) & self.shard_mask].write().unwrap();
                if let Some(idx) = guard.find_slot_index(&*heap, key, hash, atoms) {
                    if ops.is_empty() {
                        return Ok(Vec::new());
                    }
                    let Some(SetSlot::Occupied(entry)) = guard.slot_at_mut(idx) else {
                        return Err(HeapErr::BadArg);
                    };
                    let old_w = entry.row.words.len();
                    let out = apply_counter_ops_on_row(
                        &mut entry.row,
                        &mut entry.key_word,
                        self.keypos_1based,
                        heap,
                        ops,
                    )?;
                    let dw = entry.row.words.len() as i64 - old_w as i64;
                    if dw != 0 {
                        guard.word_count = (guard.word_count as isize + dw as isize) as usize;
                        self.record_deltas(0, dw);
                    }
                    Ok(out)
                } else {
                    let (key_word, row, out) = prepare_default(heap)?;
                    let fixed = self.is_fixed();
                    let (di, dw, retired) = guard.insert_row(hash, key_word, row, atoms, fixed);
                    debug_assert!(retired.is_none());
                    self.record_deltas(di, dw);
                    Ok(out)
                }
            }
            EtsStorage::OrderedSet(store) => {
                let mut guard = store.write().unwrap();
                if let Some(entry) = guard.get_mut(&*heap, key, atoms) {
                    if ops.is_empty() {
                        return Ok(Vec::new());
                    }
                    let old_w = entry.row.words.len();
                    let out = apply_counter_ops_on_row(
                        &mut entry.row,
                        &mut entry.key_word,
                        self.keypos_1based,
                        heap,
                        ops,
                    )?;
                    let dw = entry.row.words.len() as i64 - old_w as i64;
                    if dw != 0 {
                        guard.word_count = (guard.word_count as isize + dw as isize) as usize;
                        self.record_deltas(0, dw);
                    }
                    Ok(out)
                } else {
                    let (key_word, row, out) = prepare_default(heap)?;
                    let (ins, dw, retired) =
                        guard.insert_delta(OrderedEntry { key_word, row }, atoms);
                    debug_assert!(ins && retired.is_none());
                    self.record_deltas(1, dw);
                    Ok(out)
                }
            }
            EtsStorage::OrderedCatree(tree) => {
                tree.with_write_base_in_heap(heap, key, atoms, |st, heap| {
                    if let Some(entry) = st.get_mut(&*heap, key, atoms) {
                        if ops.is_empty() {
                            return Ok(Vec::new());
                        }
                        let old_w = entry.row.words.len();
                        let out = apply_counter_ops_on_row(
                            &mut entry.row,
                            &mut entry.key_word,
                            self.keypos_1based,
                            heap,
                            ops,
                        )?;
                        let dw = entry.row.words.len() as i64 - old_w as i64;
                        if dw != 0 {
                            st.word_count = (st.word_count as isize + dw as isize) as usize;
                            self.record_deltas(0, dw);
                        }
                        Ok(out)
                    } else {
                        let (key_word, row, out) = prepare_default(heap)?;
                        let (ins, dw, retired) =
                            st.insert_delta(OrderedEntry { key_word, row }, atoms);
                        debug_assert!(ins && retired.is_none());
                        self.record_deltas(1, dw);
                        Ok(out)
                    }
                })
            }
            EtsStorage::Bag { .. } => Err(HeapErr::BadArg),
        }
    }

    // --- Navigation (`first`, `last`, `next`, `prev`, `slot`, `tab2list`) ---

    pub fn first_in_heap(&self, heap: &mut HeapMut<'_>) -> Option<RawWord> {
        match &self.storage {
            EtsStorage::OrderedSet(store) => {
                let guard = store.read().unwrap();
                let first = guard.first()?;
                Some(first.row.copy_to_heap(heap, first.key_word))
            }
            EtsStorage::OrderedCatree(tree) => tree.first_copy(heap, self.atoms.as_deref()),
            EtsStorage::Set(shards) => {
                for s in shards.iter() {
                    let guard = s.read().unwrap();
                    for slot in guard.iter_slots() {
                        if let SetSlot::Occupied(e) = slot {
                            return Some(e.row.copy_to_heap(heap, e.key_word));
                        }
                    }
                }
                None
            }
            EtsStorage::Bag { shards, .. } => {
                for s in shards.iter() {
                    let guard = s.read().unwrap();
                    for slot in guard.iter_slots() {
                        if let BagSlot::Occupied(e) = slot
                            && let Some(row) = e.rows.first()
                        {
                            return Some(row.copy_to_heap(heap, e.key_word));
                        }
                    }
                }
                None
            }
        }
    }

    /// `ets:last/1`. A hash table's last key is its first (`db_last_hash` is
    /// `db_first_hash` in `erl_db_hash.c`).
    pub fn last_in_heap(&self, heap: &mut HeapMut<'_>) -> Option<RawWord> {
        match &self.storage {
            EtsStorage::OrderedSet(store) => {
                let guard = store.read().unwrap();
                let last = guard.last()?;
                Some(last.row.copy_to_heap(heap, last.key_word))
            }
            EtsStorage::OrderedCatree(tree) => tree.last_copy(heap, self.atoms.as_deref()),
            _ => self.first_in_heap(heap),
        }
    }

    pub fn next_in_heap(
        &self,
        heap: &mut HeapMut<'_>,
        key: RawWord,
    ) -> Result<Option<RawWord>, HeapErr> {
        match &self.storage {
            EtsStorage::OrderedSet(store) => {
                let guard = store.read().unwrap();
                Ok(guard
                    .next_entry(&*heap, key, self.atoms.as_deref())
                    .map(|e| e.row.copy_to_heap(heap, e.key_word)))
            }
            EtsStorage::OrderedCatree(tree) => Ok(tree.next_copy(heap, key, self.atoms.as_deref())),
            EtsStorage::Set(shards) => {
                let atoms = self.atoms.as_deref();
                let hash = hash_term_exact(&*heap, key, atoms.and_then(AtomTable::fun_table));
                let start_shard = (hash as usize) & self.shard_mask;
                let mut after_slot = {
                    let guard = shards[start_shard].read().unwrap();
                    let found = if self.is_fixed() {
                        guard.find_slot_or_fixed_tombstone_index(&*heap, key, hash, atoms)
                    } else {
                        guard.find_slot_index(&*heap, key, hash, atoms)
                    };
                    match found {
                        Some(slot_idx) => slot_idx + 1,
                        None => return Err(HeapErr::BadArg),
                    }
                };
                for s_idx in start_shard..shards.len() {
                    let guard = shards[s_idx].read().unwrap();
                    for slot in guard.iter_slots().skip(after_slot) {
                        if let SetSlot::Occupied(e) = slot {
                            return Ok(Some(e.row.copy_to_heap(heap, e.key_word)));
                        }
                    }
                    after_slot = 0;
                }
                Ok(None)
            }
            EtsStorage::Bag { shards, .. } => {
                let atoms = self.atoms.as_deref();
                let hash = hash_term_exact(&*heap, key, atoms.and_then(AtomTable::fun_table));
                let start_shard = (hash as usize) & self.shard_mask;
                let mut after_slot = {
                    let guard = shards[start_shard].read().unwrap();
                    let found = if self.is_fixed() {
                        guard.find_slot_or_fixed_tombstone_index(&*heap, key, hash, atoms)
                    } else {
                        guard.find_slot_index(&*heap, key, hash, atoms)
                    };
                    match found {
                        Some(slot_idx) => slot_idx + 1,
                        None => return Err(HeapErr::BadArg),
                    }
                };
                for s_idx in start_shard..shards.len() {
                    let guard = shards[s_idx].read().unwrap();
                    for slot in guard.iter_slots().skip(after_slot) {
                        if let BagSlot::Occupied(e) = slot
                            && let Some(r) = e.rows.first()
                        {
                            return Ok(Some(r.copy_to_heap(heap, e.key_word)));
                        }
                    }
                    after_slot = 0;
                }
                Ok(None)
            }
        }
    }

    /// `ets:prev/2`. A hash table's previous key is its next one
    /// (`db_prev_hash` is `db_next_hash` in `erl_db_hash.c`).
    pub fn prev_in_heap(
        &self,
        heap: &mut HeapMut<'_>,
        key: RawWord,
    ) -> Result<Option<RawWord>, HeapErr> {
        match &self.storage {
            EtsStorage::OrderedSet(store) => {
                let guard = store.read().unwrap();
                Ok(guard
                    .prev_entry(&*heap, key, self.atoms.as_deref())
                    .map(|e| e.row.copy_to_heap(heap, e.key_word)))
            }
            EtsStorage::OrderedCatree(tree) => Ok(tree.prev_copy(heap, key, self.atoms.as_deref())),
            _ => self.next_in_heap(heap, key),
        }
    }

    /// The number of `ets:slot/2` slots: an ordered table's objects, a hash
    /// table's buckets.
    pub fn slot_count(&self) -> usize {
        match &self.storage {
            EtsStorage::OrderedSet(store) => store.read().unwrap().len(),
            EtsStorage::OrderedCatree(_) => self.len(),
            EtsStorage::Set(shards) => shards.iter().map(|s| s.read().unwrap().slot_count()).sum(),
            EtsStorage::Bag { shards, .. } => {
                shards.iter().map(|s| s.read().unwrap().slot_count()).sum()
            }
        }
    }

    pub fn slot_in_heap(&self, heap: &mut HeapMut<'_>, pos_0based: usize) -> Option<RawWord> {
        match &self.storage {
            EtsStorage::OrderedSet(store) => {
                let guard = store.read().unwrap();
                let e = guard.get_by_rank(pos_0based)?;
                Some(copy_single_row_as_list(&e.row, heap))
            }
            EtsStorage::OrderedCatree(tree) => {
                tree.slot_copy(heap, pos_0based, self.atoms.as_deref())
            }
            // A hash table's slot is a bucket, as in `db_slot_hash`: possibly
            // empty, numbered across the shards as the chunked select walks them.
            EtsStorage::Set(shards) => {
                let mut rem = pos_0based;
                for s in shards.iter() {
                    let guard = s.read().unwrap();
                    if let Some(slot) = guard.slot_at(rem) {
                        let SetSlot::Occupied(e) = slot else {
                            return Some(RawWord::nil());
                        };
                        return Some(copy_single_row_as_list(&e.row, heap));
                    }
                    rem -= guard.slot_count();
                }
                None
            }
            EtsStorage::Bag { shards, .. } => {
                let mut rem = pos_0based;
                for s in shards.iter() {
                    let guard = s.read().unwrap();
                    if let Some(slot) = guard.slot_at(rem) {
                        let BagSlot::Occupied(e) = slot else {
                            return Some(RawWord::nil());
                        };
                        let mut acc = RawWord::nil();
                        for r in e.rows.iter().rev() {
                            let copied = r.copy_to_heap(heap, r.root);
                            acc = heap.alloc_cons(copied, acc);
                        }
                        return Some(acc);
                    }
                    rem -= guard.slot_count();
                }
                None
            }
        }
    }

    pub fn tab2list_in_heap(&self, heap: &mut HeapMut<'_>) -> RawWord {
        let mut rows: Vec<RawWord> = Vec::new();
        match &self.storage {
            EtsStorage::OrderedSet(store) => {
                let guard = store.read().unwrap();
                rows.reserve(guard.len());
                let mut cursor = guard.cursor_first();
                while let Some(e) = cursor.next_forward() {
                    rows.push(e.row.copy_to_heap(heap, e.row.root));
                }
            }
            EtsStorage::OrderedCatree(tree) => {
                tree.visit_all_bases(self.atoms.as_deref(), |st| {
                    rows.reserve(st.len());
                    let mut cursor = st.cursor_first();
                    while let Some(e) = cursor.next_forward() {
                        rows.push(e.row.copy_to_heap(heap, e.row.root));
                    }
                });
            }
            EtsStorage::Set(shards) => {
                for s in shards.iter() {
                    let guard = s.read().unwrap();
                    for slot in guard.iter_slots() {
                        if let SetSlot::Occupied(e) = slot {
                            rows.push(e.row.copy_to_heap(heap, e.row.root));
                        }
                    }
                }
            }
            EtsStorage::Bag { shards, .. } => {
                for s in shards.iter() {
                    let guard = s.read().unwrap();
                    for slot in guard.iter_slots() {
                        if let BagSlot::Occupied(e) = slot {
                            for r in &e.rows {
                                rows.push(r.copy_to_heap(heap, r.root));
                            }
                        }
                    }
                }
            }
        }
        let mut acc = RawWord::nil();
        for w in rows.into_iter().rev() {
            acc = heap.alloc_cons(w, acc);
        }
        acc
    }

    /// Exports a clone of every live [`DetachedRow`] in `self`, for capturing a boot image.
    ///
    /// Ordered stores export under one read guard, while hash shards and CATree
    /// bases are visited through separate read windows; the aggregate is a
    /// consistent whole only when writers are quiescent during the capture.
    #[must_use]
    pub fn export_rows(&self) -> Vec<DetachedRow> {
        let mut rows = Vec::new();
        match &self.storage {
            EtsStorage::OrderedSet(store) => {
                let guard = store.read().unwrap();
                rows.reserve(guard.len());
                let mut cursor = guard.cursor_first();
                while let Some(e) = cursor.next_forward() {
                    rows.push(e.row.clone());
                }
            }
            EtsStorage::OrderedCatree(tree) => {
                tree.visit_all_bases(self.atoms.as_deref(), |st| {
                    rows.reserve(st.len());
                    let mut cursor = st.cursor_first();
                    while let Some(e) = cursor.next_forward() {
                        rows.push(e.row.clone());
                    }
                });
            }
            EtsStorage::Set(shards) => {
                for s in shards.iter() {
                    let guard = s.read().unwrap();
                    for slot in guard.iter_slots() {
                        if let SetSlot::Occupied(e) = slot {
                            rows.push(e.row.clone());
                        }
                    }
                }
            }
            EtsStorage::Bag { shards, .. } => {
                for s in shards.iter() {
                    let guard = s.read().unwrap();
                    for slot in guard.iter_slots() {
                        if let BagSlot::Occupied(e) = slot {
                            for r in &e.rows {
                                rows.push(r.clone());
                            }
                        }
                    }
                }
            }
        }
        rows
    }

    /// The keys a fixed hash table keeps after `delete` so `ets:next/2` and
    /// `ets:prev/2` can continue from them, one `[Key]` row per key.
    ///
    /// A one-element list is never a live row (rows are tuples), so an image can
    /// carry these beside [`Self::export_rows`] and tell them apart. Ordered
    /// tables keep no such keys: they continue from any key by order.
    #[must_use]
    pub fn export_fixed_anchors(&self) -> Vec<DetachedRow> {
        fn anchor_row(ft: &FixedTombstoneKey) -> DetachedRow {
            let mut words: EtsWordVec = Vec::new_in(OriginAlloc::new());
            let mut shared_bins: EtsBinVec = Vec::new_in(OriginAlloc::new());
            let mut cold_refs: EtsColdVec = Vec::new_in(OriginAlloc::new());
            let base = match &ft.boxed_row {
                Some(key_row) => {
                    words.extend_from_slice(&key_row.words);
                    shared_bins.extend(key_row.shared_bins.iter().map(Arc::clone));
                    cold_refs.extend(key_row.cold_refs.iter().cloned());
                    key_row.words.len()
                }
                None => 0,
            };
            words.push(ft.key_word);
            words.push(RawWord::nil());
            DetachedRow::from_parts(
                words,
                shared_bins,
                cold_refs,
                RawWord::direct(TAG_CONS, SPACE_DETACHED, base),
            )
        }
        let mut anchors = Vec::new();
        if !self.is_fixed() {
            return anchors;
        }
        match &self.storage {
            EtsStorage::Set(shards) => {
                for s in shards.iter() {
                    let guard = s.read().unwrap_or_else(std::sync::PoisonError::into_inner);
                    for slot in guard.iter_slots() {
                        if let SetSlot::FixedTombstone(ft) = slot {
                            anchors.push(anchor_row(ft));
                        }
                    }
                }
            }
            EtsStorage::Bag { shards, .. } => {
                for s in shards.iter() {
                    let guard = s.read().unwrap_or_else(std::sync::PoisonError::into_inner);
                    for slot in guard.iter_slots() {
                        if let BagSlot::FixedTombstone(ft) = slot {
                            anchors.push(anchor_row(ft));
                        }
                    }
                }
            }
            EtsStorage::OrderedSet(_) | EtsStorage::OrderedCatree(_) => {}
        }
        anchors
    }

    /// Whether `row` is a `[Key]` anchor from [`Self::export_fixed_anchors`]
    /// rather than a live tuple row.
    #[must_use]
    pub fn is_fixed_anchor_row(row: &DetachedRow) -> bool {
        (row.root.0 & TAG_MASK) == TAG_CONS
    }

    /// Re-creates the deleted-key marker a [`Self::export_fixed_anchors`] row
    /// describes: the key is stored and deleted again as a fixed table does.
    ///
    /// Call after the table's fixation is re-applied (a later unfixed insert
    /// would rehash the shard and discard earlier markers), and only for a hash
    /// table.
    ///
    /// # Errors
    /// `HeapErr::BadArg` for a row that is not a well-formed `[Key]` anchor, for
    /// a table that is not fixed or keeps no such markers, or when a live row
    /// already holds the key.
    pub fn restore_fixed_anchor(&self, anchor: DetachedRow) -> Result<(), HeapErr> {
        if !matches!(self.storage, EtsStorage::Set(_) | EtsStorage::Bag { .. })
            || !Self::is_fixed_anchor_row(&anchor)
            || !self.is_fixed()
        {
            return Err(HeapErr::BadArg);
        }
        // The cons cell is the last object and holds the key and `[]`; the key
        // row's words precede it, so a boxed key's pointers stay valid.
        let cell = anchor.root.ptr_index();
        let (key, tail) = match anchor.words.get(cell..) {
            Some([key, tail]) => (*key, *tail),
            _ => return Err(HeapErr::BadArg),
        };
        if !tail.is_nil()
            || (key.is_direct_ptr()
                && (key.ptr_space() != SPACE_DETACHED || key.ptr_index() >= cell))
            || key.is_non_value()
        {
            return Err(HeapErr::BadArg);
        }
        // Wrap the key in a tuple with it at `keypos`, so the ordinary insert
        // and delete paths place the marker. The row keeps the anchor's binary
        // and resource references the boxed key points into.
        let mut row = anchor;
        row.words.truncate(cell);
        row.words.push(RawWord::tuple_header(self.keypos_1based));
        for pos in 1..=self.keypos_1based {
            row.words.push(if pos == self.keypos_1based {
                key
            } else {
                RawWord::nil()
            });
        }
        row.root = RawWord::direct(TAG_TUPLE, SPACE_DETACHED, cell);
        let key = row
            .root_tuple_element_1based(self.keypos_1based)
            .ok_or(HeapErr::BadArg)?;
        let atoms = self.atoms.as_deref();
        let funs = atoms.and_then(AtomTable::fun_table);
        let hash = hash_term_exact(&row, key, funs);
        let marker = row.clone();
        let removed = match &self.storage {
            EtsStorage::Set(shards) => {
                let mut guard = shards[(hash as usize) & self.shard_mask]
                    .write()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if guard.find_slot_index(&row, key, hash, atoms).is_some() {
                    return Err(HeapErr::BadArg);
                }
                let (di, dw, retired) = guard.insert_row(hash, key, row, atoms, true);
                self.record_deltas(di, dw);
                let idx = guard
                    .find_slot_index(&marker, key, hash, atoms)
                    .ok_or(HeapErr::BadArg)?;
                let removed = guard.remove_at(idx, true).ok_or(HeapErr::BadArg)?;
                self.record_deltas(-1, -(removed.words.len() as i64));
                drop(guard);
                drop((retired, removed));
                1
            }
            EtsStorage::Bag { shards, dedup_rows } => {
                let mut guard = shards[(hash as usize) & self.shard_mask]
                    .write()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if guard.find_slot_index(&row, key, hash, atoms).is_some() {
                    return Err(HeapErr::BadArg);
                }
                let (di, dw, retired) = guard.insert_row(hash, key, row, *dedup_rows, atoms, true);
                self.record_deltas(di, dw);
                let idx = guard
                    .find_slot_index(&marker, key, hash, atoms)
                    .ok_or(HeapErr::BadArg)?;
                let (rows, words) = guard.remove_bucket_at(idx, true).ok_or(HeapErr::BadArg)?;
                let n = rows.len();
                self.record_deltas(-(n as i64), -(words as i64));
                drop(guard);
                drop((retired, rows));
                n
            }
            EtsStorage::OrderedSet(_) | EtsStorage::OrderedCatree(_) => {
                return Err(HeapErr::BadArg);
            }
        };
        self.note_kept(removed);
        Ok(())
    }

    /// Inserts a pre-built [`DetachedRow`] directly into `self` without touching a `HeapMut`.
    pub fn insert_detached_row(&self, row: DetachedRow) -> Result<(), HeapErr> {
        let key_word = row
            .root_tuple_element_1based(self.keypos_1based)
            .ok_or(HeapErr::BadArg)?;
        let atoms = self.atoms.as_deref();
        let funs = atoms.and_then(AtomTable::fun_table);
        let retired = match &self.storage {
            EtsStorage::Set(shards) => {
                let hash = hash_term_exact(&row, key_word, funs);
                let shard_idx = (hash as usize) & self.shard_mask;
                let mut guard = shards[shard_idx].write().unwrap();
                let fixed = self.is_fixed();
                let (di, dw, retired) = guard.insert_row(hash, key_word, row, atoms, fixed);
                self.record_deltas(di, dw);
                retired
            }
            EtsStorage::OrderedSet(store) => {
                let mut guard = store.write().unwrap();
                let (ins, dw, retired) = guard.insert_delta(OrderedEntry { key_word, row }, atoms);
                self.record_deltas(i64::from(ins), dw);
                retired
            }
            EtsStorage::OrderedCatree(tree) => {
                let row_src = row.clone();
                tree.with_write_base(&row_src, key_word, atoms, |st| {
                    let (ins, dw, retired) = st.insert_delta(OrderedEntry { key_word, row }, atoms);
                    self.record_deltas(i64::from(ins), dw);
                    retired
                })
            }
            EtsStorage::Bag { shards, dedup_rows } => {
                let hash = hash_term_exact(&row, key_word, funs);
                let shard_idx = (hash as usize) & self.shard_mask;
                let mut guard = shards[shard_idx].write().unwrap();
                let fixed = self.is_fixed();
                let (di, dw, retired) =
                    guard.insert_row(hash, key_word, row, *dedup_rows, atoms, fixed);
                self.record_deltas(di, dw);
                retired
            }
        };
        drop(retired);
        Ok(())
    }

    // --- Select / Count / Delete / MatchObject ---

    pub fn select_in_heap(
        &self,
        heap: &mut HeapMut<'_>,
        ms: &CompiledMatchSpec,
        host: &dyn Host,
    ) -> RawWord {
        let mut scan = ScanState::new();
        let mut out_words: Vec<RawWord> = Vec::new();
        let atoms = self.atoms.as_deref();

        self.for_each_row_with_key_hint(ms, |row| {
            if !ms.might_match_row(row) {
                return;
            }
            if let Some(val) = ms.eval_to_heap(row, &mut scan, atoms, host, heap) {
                out_words.push(val);
            }
        });

        let mut acc = RawWord::nil();
        for w in out_words.into_iter().rev() {
            acc = heap.alloc_cons(w, acc);
        }
        acc
    }

    pub fn select_count(&self, ms: &CompiledMatchSpec, host: &dyn Host) -> usize {
        let mut scan = ScanState::new();
        let mut count = 0usize;
        let atoms = self.atoms.as_deref();
        self.for_each_row_with_key_hint(ms, |row| {
            if ms.might_match_row(row) && ms.matches_true(row, &mut scan, atoms, host) {
                count += 1;
            }
        });
        count
    }

    /// Deletes matching rows. Host operations run under storage guards and
    /// must be bounded and avoid reentering this table.
    pub fn select_delete(&self, ms: &CompiledMatchSpec, host: &dyn Host) -> usize {
        let mut scan = ScanState::new();
        let mut deleted = 0usize;
        let atoms = self.atoms.as_deref();
        let mut retired_rows = Vec::new();
        let mut retired_stores = Vec::new();

        match &self.storage {
            EtsStorage::Set(shards) => {
                for s in shards.iter() {
                    let mut retired = Vec::new();
                    let mut guard = s.write().unwrap();
                    let fixed = self.is_fixed();
                    let mut d_items = 0i64;
                    let mut d_words = 0i64;
                    for idx in 0..guard.slot_count() {
                        let should_del = match guard.slot_at(idx) {
                            Some(SetSlot::Occupied(e)) => {
                                ms.matches_true(&e.row, &mut scan, atoms, host)
                            }
                            _ => false,
                        };
                        if should_del && let Some(row) = guard.remove_at(idx, fixed) {
                            deleted += 1;
                            d_items -= 1;
                            d_words -= row.words.len() as i64;
                            retired.push(row);
                        }
                    }
                    self.record_deltas(d_items, d_words);
                }
            }
            EtsStorage::OrderedSet(store) => {
                let mut guard = store.write().unwrap();
                let (n, words) = guard.remove_matching(
                    |row| ms.matches_true(row, &mut scan, atoms, host),
                    &mut retired_rows,
                    &mut retired_stores,
                );
                deleted += n;
                self.record_deltas(-(n as i64), -(words as i64));
            }
            EtsStorage::OrderedCatree(tree) => {
                let (n, d_words) =
                    tree.select_delete(ms, atoms, host, &mut retired_rows, &mut retired_stores);
                deleted += n;
                self.record_deltas(-(n as i64), d_words);
            }
            EtsStorage::Bag { shards, .. } => {
                for s in shards.iter() {
                    let mut retired = Vec::new();
                    let mut guard = s.write().unwrap();
                    let fixed = self.is_fixed();
                    let mut shard_d = 0usize;
                    let mut shard_dw = 0usize;
                    for idx in 0..guard.slot_count() {
                        let (d, dw) = guard.retain_rows_at(
                            idx,
                            self.keypos_1based,
                            fixed,
                            |r| !ms.matches_true(r, &mut scan, atoms, host),
                            &mut retired,
                        );
                        deleted += d;
                        shard_d += d;
                        shard_dw += dw;
                    }
                    if shard_d > 0 || shard_dw > 0 {
                        self.record_deltas(-(shard_d as i64), -(shard_dw as i64));
                    }
                }
            }
        }
        if deleted > 0 && self.is_fixed() {
            self.note_kept(deleted);
        }
        deleted
    }

    pub fn match_object_in_heap(
        &self,
        heap: &mut HeapMut<'_>,
        atoms: &AtomTable,
        pat_word: RawWord,
    ) -> Result<RawWord, HeapErr> {
        let ms = CompiledMatchSpec::compile_match_object_from_heap(heap, atoms, pat_word)?;
        // A pattern has no special forms, so no process is consulted.
        let host = crate::match_spec::LocalProcess {
            self_pid: RawWord::nil(),
            node: 0,
        };
        Ok(self.select_in_heap(heap, &ms, &host))
    }

    /// Bounded range select over an `ordered_set` B-tree or `DbTableCATree` from `from`
    /// (forward or `backward`), appending each match's value to `found` in visit order and
    /// counting it in `got`. Without `found`, counts only matches whose value is `true`.
    /// The positive visit budget counts examined rows. Match execution and
    /// materializing results or the resume key can do additional work.
    /// Host operations run under storage guards and must be bounded and avoid
    /// reentering this table.
    #[allow(clippy::too_many_arguments)]
    pub fn ordered_select_walk(
        &self,
        heap: &mut HeapMut<'_>,
        ms: &CompiledMatchSpec,
        host: &dyn Host,
        from: WalkFrom,
        backward: bool,
        end_condition: Option<RawWord>,
        chunk: usize,
        budget: usize,
        mut found: Option<&mut Vec<RawWord>>,
        got: &mut usize,
    ) -> Result<OrderedWalk, HeapErr> {
        let atoms = self.atoms.as_deref();
        match &self.storage {
            EtsStorage::OrderedCatree(tree) => Ok(tree.ordered_select_walk(
                heap,
                ms,
                atoms,
                host,
                from,
                backward,
                end_condition,
                chunk,
                budget,
                found,
                got,
            )),
            EtsStorage::OrderedSet(store) => {
                let guard = store.read().unwrap();
                let forward = !backward;
                let mut cursor = match from {
                    WalkFrom::End => {
                        if forward {
                            guard.cursor_first()
                        } else {
                            guard.cursor_last()
                        }
                    }
                    WalkFrom::After(key) => guard.cursor_after(&*heap, key, atoms, forward),
                    WalkFrom::PartlyBound(pb) => {
                        guard.cursor_partly_bound(&*heap, pb, atoms, forward)
                    }
                };
                let mut scan = ScanState::new();
                let mut last: Option<&OrderedEntry> = None;
                let mut visits = 0usize;
                let mut exhausted = false;
                let past_end = if backward {
                    Ordering::Greater
                } else {
                    Ordering::Less
                };
                while let Some(entry) = cursor.next(forward) {
                    if let (Some(end), Some(atoms_ref)) = (end_condition, atoms)
                        && cmp_partly_bound(&*heap, end, &entry.row, entry.key_word, atoms_ref)
                            == past_end
                    {
                        break;
                    }
                    last = Some(entry);
                    eval_and_take_match(
                        ms,
                        &entry.row,
                        &mut scan,
                        atoms,
                        host,
                        heap,
                        found.as_deref_mut(),
                        got,
                    );
                    visits += 1;
                    if visits >= budget {
                        exhausted = true;
                        break;
                    }
                    if chunk > 0 && *got == chunk {
                        break;
                    }
                }
                let last = last.map(|entry| entry.row.copy_to_heap(heap, entry.key_word));
                Ok(OrderedWalk {
                    last,
                    exhausted,
                    visited: visits,
                })
            }
            _ => Err(HeapErr::BadArg),
        }
    }

    /// Matches the object of an ordered table whose key is `key`, if any. A
    /// match's value goes to `found`; without it, a match whose value is `true`
    /// is counted in `got`.
    pub fn ordered_select_key(
        &self,
        heap: &mut HeapMut<'_>,
        ms: &CompiledMatchSpec,
        host: &dyn Host,
        key: RawWord,
        found: Option<&mut Vec<RawWord>>,
        got: &mut usize,
    ) -> Result<(), HeapErr> {
        let atoms = self.atoms.as_deref();
        match &self.storage {
            EtsStorage::OrderedCatree(tree) => {
                tree.with_read_base_in_heap(heap, key, atoms, |st, heap| {
                    if let Some(entry) = st.get(&*heap, key, atoms) {
                        let mut scan = ScanState::new();
                        eval_and_take_match(
                            ms, &entry.row, &mut scan, atoms, host, heap, found, got,
                        );
                    }
                });
                Ok(())
            }
            EtsStorage::OrderedSet(store) => {
                let guard = store.read().unwrap();
                if let Some(entry) = guard.get(&*heap, key, atoms) {
                    let mut scan = ScanState::new();
                    eval_and_take_match(ms, &entry.row, &mut scan, atoms, host, heap, found, got);
                }
                Ok(())
            }
            _ => Err(HeapErr::BadArg),
        }
    }

    /// One pass of `erl_db_hash.c`'s select over a hash table, from slot
    /// `slot_ix` of the table's slots numbered in order, pushing each match
    /// onto the front of `match_list`.
    ///
    /// Shard slot counts are sampled once for the numbering; a shard that grows
    /// between that sample and its walk can shift the numbering of later slots
    /// within this pass.
    #[allow(clippy::too_many_arguments)]
    pub fn hash_select_walk(
        &self,
        heap: &mut HeapMut<'_>,
        ms: &CompiledMatchSpec,
        host: &dyn Host,
        slot_ix: usize,
        chunk: usize,
        match_list: &mut std::collections::VecDeque<RawWord>,
        got: &mut usize,
    ) -> Result<Option<usize>, HeapErr> {
        let atoms = self.atoms.as_deref();
        let mut scan = ScanState::new();
        let mut visit = |heap: &mut HeapMut<'_>, row: &DetachedRow, got: &mut usize| {
            if let Some(val) = ms.eval_to_heap(row, &mut scan, atoms, host, heap) {
                match_list.push_front(val);
                *got += 1;
            }
        };
        macro_rules! walk_shards {
            ($shards:expr, |$slot:ident, $heap:ident, $got:ident| $body:block) => {{
                let lens: Vec<usize> = $shards
                    .iter()
                    .map(|s| s.read().unwrap().slot_count())
                    .collect();
                let total: usize = lens.iter().sum();
                if total == 0 {
                    return Ok(None);
                }
                if slot_ix >= total {
                    return Err(HeapErr::BadArg);
                }
                let mut ix = slot_ix;
                let (mut shard, mut local) = (0usize, slot_ix);
                while local >= lens[shard] {
                    local -= lens[shard];
                    shard += 1;
                }
                while shard < lens.len() {
                    let guard = $shards[shard].read().unwrap();
                    while let Some($slot) = guard.slot_at(local) {
                        {
                            let $heap = &mut *heap;
                            let $got = &mut *got;
                            $body
                        }
                        local += 1;
                        ix += 1;
                        if ix >= total {
                            return Ok(None);
                        }
                        if chunk > 0 && *got >= chunk {
                            return Ok(Some(ix));
                        }
                    }
                    shard += 1;
                    local = 0;
                }
                Ok(None)
            }};
        }
        match &self.storage {
            EtsStorage::Set(shards) => walk_shards!(shards, |slot, h, g| {
                if let SetSlot::Occupied(e) = slot {
                    visit(h, &e.row, g);
                }
            }),
            EtsStorage::Bag { shards, .. } => walk_shards!(shards, |slot, h, g| {
                // OTP's bucket chain keeps a key's newest object first.
                if let BagSlot::Occupied(e) = slot {
                    for row in e.rows.iter().rev() {
                        visit(h, row, g);
                    }
                }
            }),
            EtsStorage::OrderedSet(_) | EtsStorage::OrderedCatree(_) => Err(HeapErr::BadArg),
        }
    }

    /// Matches the objects of a hash table under each of `keys`, each key once,
    /// pushing matches onto the front of `match_list` (`mpi.key_given`).
    pub fn hash_select_keys(
        &self,
        heap: &mut HeapMut<'_>,
        ms: &CompiledMatchSpec,
        host: &dyn Host,
        keys: &[RawWord],
        match_list: &mut std::collections::VecDeque<RawWord>,
        got: &mut usize,
    ) -> Result<(), HeapErr> {
        let atoms = self.atoms.as_deref();
        let funs = atoms.and_then(AtomTable::fun_table);
        let mut scan = ScanState::new();
        for (i, &key) in keys.iter().enumerate() {
            if keys[..i]
                .iter()
                .any(|&seen| term_eq_exact_cross(&*heap, seen, &*heap, key, atoms))
            {
                continue;
            }
            let hash = hash_term_exact(&*heap, key, funs);
            let shard = (hash as usize) & self.shard_mask;
            let rows: Vec<DetachedRow> = match &self.storage {
                EtsStorage::Set(shards) => {
                    let guard = shards[shard].read().unwrap();
                    match guard
                        .find_slot_index(&*heap, key, hash, atoms)
                        .and_then(|i| guard.slot_at(i))
                    {
                        Some(SetSlot::Occupied(e)) => vec![e.row.clone()],
                        _ => Vec::new(),
                    }
                }
                EtsStorage::Bag { shards, .. } => {
                    let guard = shards[shard].read().unwrap();
                    match guard
                        .find_slot_index(&*heap, key, hash, atoms)
                        .and_then(|i| guard.slot_at(i))
                    {
                        Some(BagSlot::Occupied(e)) => e.rows.iter().rev().cloned().collect(),
                        _ => Vec::new(),
                    }
                }
                EtsStorage::OrderedSet(_) | EtsStorage::OrderedCatree(_) => {
                    return Err(HeapErr::BadArg);
                }
            };
            for row in &rows {
                if let Some(val) = ms.eval_to_heap(row, &mut scan, atoms, host, heap) {
                    match_list.push_front(val);
                    *got += 1;
                }
            }
        }
        Ok(())
    }

    fn for_each_row_with_key_hint(&self, ms: &CompiledMatchSpec, mut f: impl FnMut(&DetachedRow)) {
        // Fast single-key probe when a single-clause MatchSpec pins `keypos_1based` to a literal.
        if let Some(key_word) = ms.single_literal_key_at(self.keypos_1based) {
            let consts = ms.consts();
            let atoms = self.atoms.as_deref();
            let funs = atoms.and_then(AtomTable::fun_table);
            match &self.storage {
                EtsStorage::Set(shards) => {
                    let hash = hash_term_exact(consts, key_word, funs);
                    let guard = shards[(hash as usize) & self.shard_mask].read().unwrap();
                    if let Some(idx) = guard.find_slot_index(consts, key_word, hash, atoms)
                        && let Some(SetSlot::Occupied(e)) = guard.slot_at(idx)
                    {
                        f(&e.row);
                    }
                    return;
                }
                EtsStorage::OrderedSet(store) => {
                    let guard = store.read().unwrap();
                    if let Some(entry) = guard.get(consts, key_word, atoms) {
                        f(&entry.row);
                    }
                    return;
                }
                EtsStorage::OrderedCatree(tree) => {
                    tree.with_read_base(consts, key_word, atoms, |st| {
                        if let Some(entry) = st.get(consts, key_word, atoms) {
                            f(&entry.row);
                        }
                    });
                    return;
                }
                EtsStorage::Bag { shards, .. } => {
                    let hash = hash_term_exact(consts, key_word, funs);
                    let guard = shards[(hash as usize) & self.shard_mask].read().unwrap();
                    if let Some(idx) = guard.find_slot_index(consts, key_word, hash, atoms)
                        && let Some(BagSlot::Occupied(e)) = guard.slot_at(idx)
                    {
                        for r in &e.rows {
                            f(r);
                        }
                    }
                    return;
                }
            }
        }

        match &self.storage {
            EtsStorage::OrderedSet(store) => {
                let guard = store.read().unwrap();
                let mut cursor = guard.cursor_first();
                while let Some(e) = cursor.next_forward() {
                    f(&e.row);
                }
            }
            EtsStorage::OrderedCatree(tree) => {
                tree.visit_all_bases(self.atoms.as_deref(), |st| {
                    let mut cursor = st.cursor_first();
                    while let Some(e) = cursor.next_forward() {
                        f(&e.row);
                    }
                });
            }
            EtsStorage::Set(shards) => {
                for s in shards.iter() {
                    let guard = s.read().unwrap();
                    for slot in guard.iter_slots() {
                        if let SetSlot::Occupied(e) = slot {
                            f(&e.row);
                        }
                    }
                }
            }
            EtsStorage::Bag { shards, .. } => {
                for s in shards.iter() {
                    let guard = s.read().unwrap();
                    for slot in guard.iter_slots() {
                        if let BagSlot::Occupied(e) = slot {
                            for r in &e.rows {
                                f(r);
                            }
                        }
                    }
                }
            }
        }
    }
}

#[inline(always)]
fn copy_single_row_as_list(row: &DetachedRow, heap: &mut HeapMut<'_>) -> RawWord {
    let flat_immediate_tuple = row.root.0 == RawWord::direct(TAG_TUPLE, SPACE_DETACHED, 0).0
        && row.shared_bins.is_empty()
        && row.cold_refs.is_empty()
        && row
            .words
            .first()
            .is_some_and(|hdr| (hdr.0 & HDR_SUBTAG_MASK) == HDR_TUPLE)
        && row.words[1..].iter().all(|&w| is_immediate_word(w));
    if flat_immediate_tuple {
        let n = row.words.len();
        let top = heap.young_top;
        let total = n + 2;
        if let Some(dst) = heap.young.get_mut(top..).and_then(|s| s.get_mut(..total)) {
            dst[..n].copy_from_slice(&row.words);
            dst[n] = RawWord::direct(TAG_TUPLE, SPACE_YOUNG, top);
            dst[n + 1] = RawWord::nil();
            heap.young_top = top + total;
            return RawWord::direct(TAG_CONS, SPACE_YOUNG, top + n);
        }
    }
    let copied = row.copy_to_heap(heap, row.root);
    heap.alloc_cons(copied, RawWord::nil())
}

#[inline]
fn copy_row_element_to_heap(
    row: &DetachedRow,
    pos_1based: usize,
    heap: &mut HeapMut<'_>,
) -> Result<RawWord, HeapErr> {
    let elem = row
        .root_tuple_element_1based(pos_1based)
        .ok_or(HeapErr::BadArg)?;
    if !elem.is_direct_ptr() {
        Ok(elem)
    } else {
        Ok(row.copy_to_heap(heap, elem))
    }
}

fn copy_bag_elements_to_heap(
    rows: &[DetachedRow],
    pos_1based: usize,
    heap: &mut HeapMut<'_>,
) -> Result<RawWord, HeapErr> {
    let mut elems = Vec::with_capacity(rows.len());
    for row in rows {
        let elem = row
            .root_tuple_element_1based(pos_1based)
            .ok_or(HeapErr::BadArg)?;
        elems.push((row, elem));
    }
    let mut acc = RawWord::nil();
    for (row, elem) in elems.into_iter().rev() {
        let val = if !elem.is_direct_ptr() {
            elem
        } else {
            row.copy_to_heap(heap, elem)
        };
        acc = heap.alloc_cons(val, acc);
    }
    Ok(acc)
}

fn apply_element_updates_on_entry(
    row: &mut DetachedRow,
    key_word: &mut RawWord,
    keypos_1based: usize,
    heap: &mut HeapMut<'_>,
    updates: &[(usize, RawWord)],
) -> Result<(i64, Option<DetachedRow>), HeapErr> {
    let arity = row.root_tuple_arity().ok_or(HeapErr::BadArg)?;
    for &(pos, _) in updates {
        if pos > arity {
            return Err(HeapErr::BadArg);
        }
    }
    if updates.is_empty() {
        return Ok((0, None));
    }
    let root_idx = row.root.ptr_index();
    if updates.iter().all(|&(pos, new_val)| {
        is_immediate_word(new_val)
            && row
                .words
                .get(root_idx + pos)
                .is_some_and(|&old| is_immediate_word(old))
    }) {
        for &(pos, new_val) in updates {
            row.words[root_idx + pos] = new_val;
        }
        return Ok((0, None));
    }
    let old_w = row.words.len();
    let updated = rebuild_row_with_updates(row, heap, updates)?;
    let new_w = updated.words.len();
    let new_key = updated
        .root_tuple_element_1based(keypos_1based)
        .ok_or(HeapErr::BadArg)?;
    let retired = core::mem::replace(row, updated);
    *key_word = new_key;
    Ok((new_w as i64 - old_w as i64, Some(retired)))
}

// ============================================================================
// Chunked select (`erl_db_tree.c`, `erl_db_hash.c`)
// ============================================================================

/// Whether `w` names `'_'` or a match variable `'$N'` in the supplied atom table.
pub fn is_ms_wildcard<'a, S: TermSource<'a>>(src: S, w: RawWord, atoms: &AtomTable) -> bool {
    let _ = src;
    let Some(id) = w.as_atom() else {
        return false;
    };
    let Some(name) = atoms.resolve(id) else {
        return false;
    };
    if name == "_" {
        return true;
    }
    let Some(digits) = name.strip_prefix('$') else {
        return false;
    };
    !digits.is_empty()
        && digits.bytes().all(|b| b.is_ascii_digit())
        && (digits == "0" || !digits.starts_with('0'))
}

/// `db_is_fully_bound`: no wildcard anywhere and no map, since a map in a
/// pattern matches any superset.
pub fn ms_is_fully_bound<'a, S: TermSource<'a>>(src: S, root: RawWord, atoms: &AtomTable) -> bool {
    let mut stack = vec![root];
    while let Some(w) = stack.pop() {
        if is_ms_wildcard(src, w, atoms) {
            return false;
        }
        match src.ptr_tag(w) {
            Some(TAG_CONS) => {
                if let Some(cell) = src.object_tail(w, TAG_CONS) {
                    stack.extend(cell.iter().take(2).copied());
                }
            }
            Some(TAG_TUPLE) => {
                if let Some(t) = src.object_tail(w, TAG_TUPLE) {
                    let n = RawWord::header_payload(t[0].0);
                    stack.extend(t.iter().skip(1).take(n).copied());
                }
            }
            Some(TAG_BOXED)
                if src.object_tail(w, TAG_BOXED).is_some_and(|t| {
                    matches!(t[0].0 & HDR_SUBTAG_MASK, HDR_FLATMAP | HDR_HAMT_NODE)
                }) =>
            {
                return false;
            }
            _ => {}
        }
    }
    true
}

/// `db_has_map`.
pub fn ms_has_map<'a, S: TermSource<'a>>(src: S, root: RawWord) -> bool {
    let mut stack = vec![root];
    while let Some(w) = stack.pop() {
        match src.ptr_tag(w) {
            Some(TAG_CONS) => {
                if let Some(cell) = src.object_tail(w, TAG_CONS) {
                    stack.extend(cell.iter().take(2).copied());
                }
            }
            Some(TAG_TUPLE) => {
                if let Some(t) = src.object_tail(w, TAG_TUPLE) {
                    let n = RawWord::header_payload(t[0].0);
                    stack.extend(t.iter().skip(1).take(n).copied());
                }
            }
            Some(TAG_BOXED)
                if src.object_tail(w, TAG_BOXED).is_some_and(|t| {
                    matches!(t[0].0 & HDR_SUBTAG_MASK, HDR_FLATMAP | HDR_HAMT_NODE)
                }) =>
            {
                return true;
            }
            _ => {}
        }
    }
    false
}

fn term_cmp_named<'a, 'b, SA: TermSource<'a>, SB: TermSource<'b>>(
    sa: SA,
    a: RawWord,
    sb: SB,
    b: RawWord,
    atoms: &AtomTable,
) -> Ordering {
    term_cmp_arith_opt(sa, a, sb, b, Some(atoms))
}

/// Compares the ordered prefix of a key pattern against a ground key.
/// The first wildcard ends the comparison, including any enclosing tuple or
/// list. Match-spec evaluation checks the rest of the pattern.
pub fn cmp_partly_bound<'a, 'b, SA: TermSource<'a>, SB: TermSource<'b>>(
    pat_src: SA,
    pat: RawWord,
    key_src: SB,
    key: RawWord,
    atoms: &AtomTable,
) -> Ordering {
    cmp_bound_prefix(pat_src, pat, key_src, key, atoms).unwrap_or(Ordering::Equal)
}

// None means the prefix ended at a wildcard.
fn cmp_bound_prefix<'a, 'b, SA: TermSource<'a>, SB: TermSource<'b>>(
    pat_src: SA,
    pat: RawWord,
    key_src: SB,
    key: RawWord,
    atoms: &AtomTable,
) -> Option<Ordering> {
    if is_ms_wildcard(pat_src, pat, atoms) {
        return None;
    }
    match (pat_src.ptr_tag(pat), key_src.ptr_tag(key)) {
        (Some(TAG_CONS), Some(TAG_CONS)) => {
            let (mut a, mut b) = (pat, key);
            loop {
                let (Some(ca), Some(cb)) = (
                    pat_src.object_tail(a, TAG_CONS),
                    key_src.object_tail(b, TAG_CONS),
                ) else {
                    return Some(term_cmp_named(pat_src, a, key_src, b, atoms));
                };
                let c = cmp_bound_prefix(pat_src, ca[0], key_src, cb[0], atoms)?;
                if c != Ordering::Equal {
                    return Some(c);
                }
                let (ta, tb) = (ca[1], cb[1]);
                if pat_src.ptr_tag(ta) != Some(TAG_CONS) || key_src.ptr_tag(tb) != Some(TAG_CONS) {
                    return cmp_bound_prefix(pat_src, ta, key_src, tb, atoms);
                }
                a = ta;
                b = tb;
            }
        }
        (Some(TAG_TUPLE), Some(TAG_TUPLE)) => {
            let (Some(ta), Some(tb)) = (
                pat_src.object_tail(pat, TAG_TUPLE),
                key_src.object_tail(key, TAG_TUPLE),
            ) else {
                return Some(term_cmp_named(pat_src, pat, key_src, key, atoms));
            };
            let (na, nb) = (
                RawWord::header_payload(ta[0].0),
                RawWord::header_payload(tb[0].0),
            );
            if na != nb {
                return Some(na.cmp(&nb));
            }
            for i in 1..=na {
                let c = cmp_bound_prefix(pat_src, ta[i], key_src, tb[i], atoms)?;
                if c != Ordering::Equal {
                    return Some(c);
                }
            }
            Some(Ordering::Equal)
        }
        _ => Some(term_cmp_named(pat_src, pat, key_src, key, atoms)),
    }
}

/// Whether pattern `a` can match a key beyond any pattern `b` can, in direction `toward`.
pub fn partly_bound_can_match<'a, S: TermSource<'a>>(
    src: S,
    a: RawWord,
    b: RawWord,
    toward: Ordering,
    atoms: &AtomTable,
) -> bool {
    can_match_step(src, a, b, toward, atoms).0
}

fn term_def<'a, S: TermSource<'a>>(src: S, w: RawWord) -> u64 {
    if w.0 == dreamvm_core_word::EMPTY_TUPLE_RAW {
        return 2;
    }
    match src.ptr_tag(w) {
        Some(TAG_CONS) => 1,
        Some(TAG_TUPLE) => 2,
        Some(TAG_BOXED) => {
            let sub = src
                .object_tail(w, TAG_BOXED)
                .map_or(0, |t| t[0].0 & HDR_SUBTAG_MASK);
            let canonical = match sub {
                HDR_HEAP_BIN | HDR_SUB_BIN | HDR_REFC_BIN => HDR_HEAP_BIN,
                HDR_FLATMAP | HDR_HAMT_NODE => HDR_FLATMAP,
                other => other,
            };
            0x100 | canonical
        }
        _ if w.as_small().is_some() => 3,
        _ if w.is_atom() => 4,
        _ if w.is_nil() => 5,
        _ => 0x200 | (w.0 & 0xFF),
    }
}

/// Returns `(can_match_beyond, decided)` using canonical BEAM arithmetic term order,
/// stopping at distinct concrete representations (such as `1` vs `1.0`) to match
/// `do_partly_bound_can_match_*` (`erl_db_tree.c`).
fn can_match_step<'a, S: TermSource<'a>>(
    src: S,
    a: RawWord,
    b: RawWord,
    toward: Ordering,
    atoms: &AtomTable,
) -> (bool, bool) {
    let (wa, wb) = (is_ms_wildcard(src, a, atoms), is_ms_wildcard(src, b, atoms));
    if wa {
        return (!wb, true);
    }
    if wb {
        return (false, true);
    }
    if a == b {
        return (false, false);
    }
    if term_def(src, a) != term_def(src, b) {
        return (term_cmp_named(src, a, src, b, atoms) == toward, true);
    }
    match (src.ptr_tag(a), src.ptr_tag(b)) {
        (Some(TAG_TUPLE), Some(TAG_TUPLE)) => {
            let (Some(ta), Some(tb)) =
                (src.object_tail(a, TAG_TUPLE), src.object_tail(b, TAG_TUPLE))
            else {
                return (false, false);
            };
            let (na, nb) = (
                RawWord::header_payload(ta[0].0),
                RawWord::header_payload(tb[0].0),
            );
            if na != nb {
                return (na.cmp(&nb) == toward, true);
            }
            for i in 1..=na {
                let step = can_match_step(src, ta[i], tb[i], toward, atoms);
                if step.0 || step.1 {
                    return step;
                }
            }
            (false, false)
        }
        (Some(TAG_CONS), Some(TAG_CONS)) => {
            let (mut x, mut y) = (a, b);
            loop {
                let (Some(cx), Some(cy)) =
                    (src.object_tail(x, TAG_CONS), src.object_tail(y, TAG_CONS))
                else {
                    return (false, false);
                };
                let step = can_match_step(src, cx[0], cy[0], toward, atoms);
                if step.0 || step.1 {
                    return step;
                }
                if cx[1] == cy[1] {
                    return (false, false);
                }
                if src.ptr_tag(cx[1]) != Some(TAG_CONS) || src.ptr_tag(cy[1]) != Some(TAG_CONS) {
                    return can_match_step(src, cx[1], cy[1], toward, atoms);
                }
                x = cx[1];
                y = cy[1];
            }
        }
        _ => {
            let c = term_cmp_named(src, a, src, b, atoms);
            (c == toward, c != Ordering::Equal)
        }
    }
}

/// Evaluates `ms` on `row`, appending its heap value to `found` and counting in `got`,
/// or without `found` counting only matches whose value is `true` (no result-list
/// writes; evaluation still runs through the caller-provided scan scratch).
#[allow(clippy::too_many_arguments)]
#[inline]
fn eval_and_take_match(
    ms: &CompiledMatchSpec,
    row: &DetachedRow,
    scan: &mut ScanState,
    atoms: Option<&AtomTable>,
    host: &dyn Host,
    heap: &mut HeapMut<'_>,
    found: Option<&mut Vec<RawWord>>,
    got: &mut usize,
) {
    match found {
        Some(found) => {
            if let Some(val) = ms.eval_to_heap(row, scan, atoms, host, heap) {
                found.push(val);
                *got += 1;
            }
        }
        None => {
            if ms.matches_true(row, scan, atoms, host) {
                *got += 1;
            }
        }
    }
}

/// Where one `EtsTable::ordered_select_walk` pass starts. Key words in `After` and
/// `PartlyBound` are read through the `HeapMut` passed to that walk.
#[derive(Clone, Copy)]
pub enum WalkFrom {
    /// The table's first object, or its last walking backward.
    End,
    /// The object strictly after this key (or strictly before when walking backward).
    After(RawWord),
    /// The first key matching or after this partly bound key (or last matching
    /// or before when walking backward).
    PartlyBound(RawWord),
}

/// The end of one `EtsTable::ordered_select_walk` pass.
pub struct OrderedWalk {
    /// The key of the last object visited, in the caller's heap.
    pub last: Option<RawWord>,
    /// Whether the pass stopped on its visit budget.
    pub exhausted: bool,
    /// How many objects the pass evaluated, which is what it costs.
    pub visited: usize,
}

// ============================================================================
// Row Update & BigInt Counter Helpers
// ============================================================================

fn rebuild_row_with_updates(
    row: &DetachedRow,
    heap: &mut HeapMut<'_>,
    updates: &[(usize, RawWord)],
) -> Result<DetachedRow, HeapErr> {
    let arity = row.root_tuple_arity().ok_or(HeapErr::BadArg)?;
    let root_idx = row.root.ptr_index();
    let mut elems: Vec<RawWord> = row
        .words
        .get(root_idx + 1..root_idx + 1 + arity)
        .ok_or(HeapErr::BadArg)?
        .to_vec();

    // Resolve duplicate positions before copying so only the last value's
    // graph and backing are stored.
    let mut replacements = vec![None; arity];
    for &(pos, new_val) in updates {
        replacements[pos - 1] = Some(new_val);
    }
    let mut words: EtsWordVec = Vec::with_capacity_in(row.words.len().max(16), OriginAlloc::new());
    words.push(RawWord::nil());
    let mut shared_bins: EtsBinVec = Vec::new_in(OriginAlloc::new());
    let mut cold_refs: EtsColdVec = Vec::new_in(OriginAlloc::new());
    let mut row_memo: HashMap<u64, RawWord> = HashMap::new();
    let mut heap_memo: HashMap<u64, RawWord> = HashMap::new();

    for (slot, replacement) in elems.iter_mut().zip(replacements) {
        *slot = if let Some(value) = replacement {
            copy_heap_to_slab_iter(
                heap,
                value,
                SPACE_DETACHED,
                &mut words,
                &mut shared_bins,
                &mut cold_refs,
                &mut heap_memo,
            )?
        } else {
            copy_detached_subdag(
                row,
                *slot,
                &mut words,
                &mut shared_bins,
                &mut cold_refs,
                &mut row_memo,
            )
        };
    }

    let tuple_idx = words.len();
    words.push(RawWord::tuple_header(arity));
    words.extend_from_slice(&elems);
    words.shrink_to_fit();
    shared_bins.shrink_to_fit();
    Ok(DetachedRow::from_parts(
        words,
        shared_bins,
        cold_refs,
        RawWord::direct(TAG_TUPLE, SPACE_DETACHED, tuple_idx),
    ))
}

/// Copies a sub-DAG of an already-valid detached `row` into the destination slab,
/// sharing bin `Arc`s and carrying cold custody over. `src.words` is indexed
/// directly and headers are `expect`ed valid, so callers pass roots that resolve
/// inside a well-formed row (as every in-tree caller does).
fn copy_detached_subdag(
    src: &DetachedRow,
    root: RawWord,
    words: &mut EtsWordVec,
    shared_bins: &mut EtsBinVec,
    cold_refs: &mut EtsColdVec,
    memo: &mut HashMap<u64, RawWord>,
) -> RawWord {
    if !root.is_direct_ptr() {
        return root;
    }
    let mut root_out = RawWord::nil();
    let mut stack: Vec<(usize, bool, RawWord)> = vec![(0, true, root)];
    while let Some((dst_slot, is_root, w)) = stack.pop() {
        let resolved = if w.is_direct_ptr() {
            if let Some(&cached) = memo.get(&w.0) {
                cached
            } else if w.tag() == TAG_CONS {
                let pair = &src.words[w.ptr_index()..w.ptr_index() + 2];
                let dst_idx = words.len();
                words.push(pair[0]);
                words.push(pair[1]);
                let out = RawWord::direct(TAG_CONS, SPACE_DETACHED, dst_idx);
                memo.insert(w.0, out);
                stack.push((dst_idx + 1, false, pair[1]));
                stack.push((dst_idx, false, pair[0]));
                out
            } else {
                let s_idx = w.ptr_index();
                let hdr = src.words[s_idx];
                let layout = decode_layout_ext(hdr.0).expect("valid detached header");
                if layout.marks_refc_bin {
                    let src_bin_id = src.words[s_idx + 1].0 as usize;
                    let dst_bin_id = shared_bins.len() as u32;
                    shared_bins.push(Arc::clone(&src.shared_bins[src_bin_id]));
                    let dst_idx = words.len();
                    words.push(hdr);
                    words.push(RawWord(dst_bin_id as u64));
                    let out = RawWord::direct(w.tag(), SPACE_DETACHED, dst_idx);
                    memo.insert(w.0, out);
                    out
                } else {
                    let obj = &src.words[s_idx..s_idx + layout.total_words];
                    if let Some((slot, generation)) = cold_handle_key(obj) {
                        for cold in row_cold_carriers(src, slot, generation) {
                            push_cold_carrier(cold_refs, cold);
                        }
                    }
                    let dst_idx = words.len();
                    words.extend_from_slice(obj);
                    let out = RawWord::direct(w.tag(), SPACE_DETACHED, dst_idx);
                    memo.insert(w.0, out);
                    for off in (layout.traced_start..layout.traced_end).rev() {
                        stack.push((dst_idx + off, false, obj[off]));
                    }
                    out
                }
            }
        } else {
            w
        };
        if is_root {
            root_out = resolved;
        } else {
            words[dst_slot] = resolved;
        }
    }
    root_out
}

fn apply_counter_ops_on_row(
    row: &mut DetachedRow,
    key_word: &mut RawWord,
    keypos_1based: usize,
    heap: &mut HeapMut<'_>,
    ops: &[CounterOp],
) -> Result<Vec<RawWord>, HeapErr> {
    let arity = row.root_tuple_arity().ok_or(HeapErr::BadArg)?;
    let root_idx = row.root.ptr_index();
    let mut staged_vals: Vec<OwnedBigInt> = Vec::with_capacity(arity);
    let mut is_int_slot = vec![false; arity];
    for (i, flag) in is_int_slot.iter_mut().enumerate() {
        let w = row.words[root_idx + 1 + i];
        match OwnedBigInt::from_compare_source(CmpSrc(&*row), w) {
            Some(bv) => {
                *flag = true;
                staged_vals.push(bv);
            }
            None => staged_vals.push(OwnedBigInt::zero()),
        }
    }

    let mut out_vals: Vec<OwnedBigInt> = Vec::with_capacity(ops.len());
    let mut touched = vec![false; arity];

    for op in ops {
        if op.pos_1based == 0 || op.pos_1based == keypos_1based || op.pos_1based > arity {
            return Err(HeapErr::BadArg);
        }
        let slot_idx = op.pos_1based - 1;
        if !is_int_slot[slot_idx] {
            return Err(HeapErr::BadArg);
        }
        let incr =
            OwnedBigInt::from_compare_source(CmpSrc(&*heap), op.incr).ok_or(HeapErr::BadArg)?;
        let mut next = staged_vals[slot_idx].add_signed(&incr)?;
        if let Some((thr_raw, set_raw)) = op.threshold {
            let thr =
                OwnedBigInt::from_compare_source(CmpSrc(&*heap), thr_raw).ok_or(HeapErr::BadArg)?;
            let set_val =
                OwnedBigInt::from_compare_source(CmpSrc(&*heap), set_raw).ok_or(HeapErr::BadArg)?;
            let triggered = if !incr.neg || incr.is_zero() {
                next.cmp_val(&thr) == Ordering::Greater
            } else {
                next.cmp_val(&thr) == Ordering::Less
            };
            if triggered {
                next = set_val;
            }
        }
        staged_vals[slot_idx] = next.clone();
        touched[slot_idx] = true;
        out_vals.push(next);
    }

    // Fast path: if every touched slot already held a Small and ends as Small, update in place!
    let all_in_place_small = (0..arity).all(|i| {
        !touched[i]
            || (!row.words[root_idx + 1 + i].is_direct_ptr()
                && staged_vals[i].try_as_small().is_some())
    });
    if all_in_place_small {
        for (i, &t) in touched.iter().enumerate() {
            if t {
                row.words[root_idx + 1 + i] = staged_vals[i].try_as_small().unwrap();
            }
        }
    } else {
        // Rebuild compact row with updated BigInt / demoted Small values.
        let mut words: EtsWordVec =
            Vec::with_capacity_in(row.words.len().max(16), OriginAlloc::new());
        words.push(RawWord::nil());
        let mut shared_bins: EtsBinVec = Vec::new_in(OriginAlloc::new());
        let mut cold_refs: EtsColdVec = Vec::new_in(OriginAlloc::new());
        let mut memo: HashMap<u64, RawWord> = HashMap::new();
        let mut new_elems: Vec<RawWord> = Vec::with_capacity(arity);
        for i in 0..arity {
            if touched[i] {
                new_elems.push(staged_vals[i].alloc_in_words(&mut words, SPACE_DETACHED));
            } else {
                let orig = row.words[root_idx + 1 + i];
                new_elems.push(copy_detached_subdag(
                    row,
                    orig,
                    &mut words,
                    &mut shared_bins,
                    &mut cold_refs,
                    &mut memo,
                ));
            }
        }
        let tuple_idx = words.len();
        words.push(RawWord::tuple_header(arity));
        words.extend_from_slice(&new_elems);
        words.shrink_to_fit();
        shared_bins.shrink_to_fit();
        let updated = DetachedRow::from_parts(
            words,
            shared_bins,
            cold_refs,
            RawWord::direct(TAG_TUPLE, SPACE_DETACHED, tuple_idx),
        );
        let new_key = updated
            .root_tuple_element_1based(keypos_1based)
            .ok_or(HeapErr::BadArg)?;
        *row = updated;
        *key_word = new_key;
    }

    Ok(out_vals
        .into_iter()
        .map(|v| v.alloc_in_heap(heap))
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cold_resources::{SharedColdResourceTable, alloc_cold_handle_in_heap};
    use crate::match_spec::LocalProcess;
    use crate::origin_alloc::AllocCategory;

    struct OnDrop<F: Fn()>(F);

    impl<F: Fn()> Drop for OnDrop<F> {
        fn drop(&mut self) {
            (self.0)();
        }
    }

    fn insert_resource_row(
        table: &EtsTable,
        resources: &SharedColdResourceTable,
        key: RawWord,
        on_drop: impl Fn() + Send + Sync + 'static,
    ) {
        let cold = resources.alloc_resource_immediate_drop(OnDrop(on_drop));
        RegionOwner::with_capacity(64, 0)
            .with_heap_mut(|heap| {
                let value = alloc_cold_handle_in_heap(heap, &cold);
                let row = heap.alloc_tuple2(key, value);
                table.insert_in_heap(heap, row).unwrap();
            })
            .unwrap();
    }

    #[test]
    fn ets_clear_publishes_all_shards_before_retiring_rows() {
        for kind in [
            EtsTableType::Set,
            EtsTableType::Bag,
            EtsTableType::DuplicateBag,
        ] {
            let resources = SharedColdResourceTable::new();
            let table = Arc::new(EtsTable::new(kind, 1).unwrap());
            let key_in_shard = |shard| {
                (0..)
                    .map(RawWord::small)
                    .find(|key| key.phash2_mix32() as usize & table.shard_mask == shard)
                    .unwrap()
            };
            let (tx, rx) = std::sync::mpsc::channel();
            let weak_table = Arc::downgrade(&table);
            insert_resource_row(&table, &resources, key_in_shard(0), move || {
                let table = weak_table.upgrade().unwrap();
                let lengths: Vec<_> = match &table.storage {
                    EtsStorage::Set(shards) => shards
                        .iter()
                        .map(|s| s.try_read().ok().map(|g| g.len))
                        .collect(),
                    EtsStorage::Bag { shards, .. } => shards
                        .iter()
                        .map(|s| s.try_read().ok().map(|g| g.row_count))
                        .collect(),
                    _ => unreachable!(),
                };
                tx.send(lengths).unwrap();
            });
            let key = key_in_shard(table.shard_mask);
            RegionOwner::with_capacity(64, 0)
                .with_heap_mut(|heap| {
                    let row = heap.alloc_tuple2(key, RawWord::small(1));
                    table.insert_in_heap(heap, row).unwrap();
                })
                .unwrap();
            assert_eq!(table.delete_all_objects_counted(), 2);
            assert_eq!(rx.try_recv().unwrap(), vec![Some(0); table.lock_count()]);
        }
    }

    #[test]
    fn ets_set_replacement_retires_rows_after_unlocking() {
        #[derive(Debug)]
        enum Replacement {
            FlatInsert,
            CompoundInsert,
            UpdateElement,
        }

        for (kind, write_concurrency) in [
            (EtsTableType::Set, EtsWriteConcurrency::Off),
            (EtsTableType::OrderedSet, EtsWriteConcurrency::Off),
            (EtsTableType::OrderedSet, EtsWriteConcurrency::On),
        ] {
            for replacement in [
                Replacement::FlatInsert,
                Replacement::CompoundInsert,
                Replacement::UpdateElement,
            ] {
                let resources = SharedColdResourceTable::new();
                let table = Arc::new(
                    EtsTable::with_options(
                        kind,
                        1,
                        None,
                        EtsTableOptions {
                            write_concurrency,
                            ..EtsTableOptions::default()
                        },
                    )
                    .unwrap(),
                );
                let key = RawWord::small(1);
                let (tx, rx) = std::sync::mpsc::channel();
                let weak_table = Arc::downgrade(&table);
                insert_resource_row(&table, &resources, key, move || {
                    let table = weak_table.upgrade().unwrap();
                    let unlocked = match &table.storage {
                        EtsStorage::Set(shards) => {
                            let shard = &shards[key.phash2_mix32() as usize & table.shard_mask];
                            shard.try_read().is_ok()
                        }
                        EtsStorage::OrderedSet(store) => store.try_read().is_ok(),
                        EtsStorage::OrderedCatree(tree) => tree.topology_stripes[tls_ets_stripe()]
                            .try_write()
                            .ok()
                            .is_some_and(|topo| {
                                let (_, base) = topo.route_extreme(true);
                                base.lock.0.try_read().is_ok()
                            }),
                        EtsStorage::Bag { .. } => unreachable!(),
                    };
                    tx.send(unlocked).unwrap();
                });
                RegionOwner::with_capacity(64, 0)
                    .with_heap_mut(|heap| {
                        let value = RawWord::small(2);
                        match replacement {
                            Replacement::FlatInsert => {
                                let row = heap.alloc_tuple2(key, value);
                                table.insert_in_heap(heap, row).unwrap();
                            }
                            Replacement::CompoundInsert => {
                                let value = heap.alloc_tuple2(key, key);
                                let row = heap.alloc_tuple2(key, value);
                                table.insert_in_heap(heap, row).unwrap();
                            }
                            Replacement::UpdateElement => {
                                assert_eq!(
                                    table.update_element_in_heap(heap, key, &[(2, value)]),
                                    Ok(true)
                                );
                                assert_eq!(table.lookup_element_in_heap(heap, key, 2), Ok(value));
                            }
                        }
                    })
                    .unwrap();
                assert!(
                    rx.try_recv().unwrap(),
                    "{replacement:?} retired the row under a writer in {kind:?} ({write_concurrency:?})"
                );
            }
        }
    }

    #[test]
    fn ets_insert_new_does_not_freeze_a_rejected_row() {
        RegionOwner::with_capacity(128, 0)
            .with_heap_mut(|heap| {
                let key = RawWord::small(1);
                let existing = heap.alloc_tuple2(key, key);
                for (kind, write_concurrency) in [
                    (EtsTableType::Set, EtsWriteConcurrency::Off),
                    (EtsTableType::Bag, EtsWriteConcurrency::Off),
                    (EtsTableType::DuplicateBag, EtsWriteConcurrency::Off),
                    (EtsTableType::OrderedSet, EtsWriteConcurrency::Off),
                    (EtsTableType::OrderedSet, EtsWriteConcurrency::On),
                ] {
                    let table = EtsTable::with_options(
                        kind,
                        1,
                        None,
                        EtsTableOptions {
                            write_concurrency,
                            ..EtsTableOptions::default()
                        },
                    )
                    .unwrap();
                    table.insert_in_heap(heap, existing).unwrap();
                    let value = crate::binary::alloc_writable_bin_raw(heap, b"value", 256);
                    let id = heap.object_tail(value, TAG_BOXED).unwrap()[1].0 as u32;
                    assert!(heap.bins.is_writable(id));
                    let candidate = heap.alloc_tuple2(key, value);
                    assert!(!table.insert_new_in_heap(heap, candidate).unwrap());
                    assert!(heap.bins.is_writable(id));
                }
            })
            .unwrap();
    }

    #[test]
    fn ets_bag_dedup_does_not_grow_the_shard() {
        let mut shard = BagShard::default();
        let atoms = None;
        for key in 0..(shard.slots.len() / 2) {
            let key = RawWord::small(key as i64);
            let row = DetachedRow::from_flat_immediate_tuple(
                &[RawWord::tuple_header(1), key],
                SPACE_DETACHED,
            );
            assert_eq!(
                shard
                    .insert_row(key.phash2_mix32() as u64, key, row, true, atoms, false)
                    .0,
                1
            );
        }
        let keys = shard.key_count;
        let capacity = shard.slots.len();
        let key = RawWord::small(0);
        let row = DetachedRow::from_flat_immediate_tuple(
            &[RawWord::tuple_header(1), key],
            SPACE_DETACHED,
        );
        assert_eq!(
            shard
                .insert_row(key.phash2_mix32() as u64, key, row, true, atoms, false)
                .0,
            0
        );
        assert_eq!(shard.row_count, keys);
        assert_eq!(shard.slots.len(), capacity);
    }

    #[test]
    fn catree_cross_base_cursor_honors_pivot_after_join() {
        let topo = CatreeTopology::new(false);
        let mut owner = RegionOwner::with_capacity(64, 0);
        owner
            .with_heap_mut(|heap| {
                let numbers = [10, 20, 30, 40].map(RawWord::small);
                let (step, base) = topo.route_to_base(&*heap, numbers[0], None);
                {
                    let mut guard = base.lock.0.write().unwrap();
                    for key in numbers {
                        let row = heap.alloc_tuple(&[key]);
                        let row = DetachedRow::from_heap_mut(heap, row).unwrap();
                        assert!(
                            guard
                                .store
                                .insert_delta(OrderedEntry { key_word: key, row }, None)
                                .0
                        );
                    }
                    topo.try_split_locked(&step, &mut guard, None);
                }
                let (left, _) = topo.route_to_base(&*heap, numbers[0], None);
                let pivot = left.upper_route.unwrap();
                topo.try_join_base(&left, None);
                let (_, joined) = topo.route_to_base(&*heap, numbers[2], None);
                let guard = joined.lock.0.read().unwrap();
                assert_eq!(guard.store.len(), 4);
                let CatreeNode::Route(pivot) = topo.node(pivot) else {
                    unreachable!();
                };
                assert_eq!(
                    guard
                        .store
                        .cursor_across_pivot(pivot, None, true)
                        .next_forward()
                        .unwrap()
                        .key_word,
                    numbers[2]
                );
                assert_eq!(
                    guard
                        .store
                        .cursor_across_pivot(pivot, None, false)
                        .next_backward()
                        .unwrap()
                        .key_word,
                    numbers[1]
                );
            })
            .unwrap();
    }

    #[test]
    fn catree_single_writes_route_compound_keys_after_a_split() {
        let table = EtsTable::with_options(
            EtsTableType::OrderedSet,
            1,
            None,
            EtsTableOptions {
                write_concurrency: EtsWriteConcurrency::On,
                ..EtsTableOptions::default()
            },
        )
        .unwrap();
        let mut owner = RegionOwner::with_capacity(128, 0);
        owner
            .with_heap_mut(|heap| {
                let keys = [10, 20, 30, 40].map(|n| heap.alloc_tuple(&[RawWord::small(n)]));
                let rows = keys.map(|key| heap.alloc_tuple2(key, RawWord::small(0)));
                table.insert_many_in_heap(heap, &rows).unwrap();

                let EtsStorage::OrderedCatree(tree) = &table.storage else {
                    panic!("expected concurrent ordered_set storage");
                };
                let topo = Arc::clone(&tree.read_topo());
                {
                    let (step, base) = topo.route_to_base(&*heap, keys[0], None);
                    topo.try_split_locked(&step, &mut base.lock.0.write().unwrap(), None);
                    let (left, _) = topo.route_to_base(&*heap, keys[0], None);
                    let (right, _) = topo.route_to_base(&*heap, keys[2], None);
                    assert_ne!(left.base_id, right.base_id);
                }
                // Keep the pivot in place while running the three single-row writes.
                let _adapt = topo.adapt_lock.lock().unwrap();

                let replacement = heap.alloc_tuple2(keys[0], RawWord::small(1));
                table.insert_in_heap(heap, replacement).unwrap();
                let inserted_existing = table.insert_new_in_heap(heap, rows[1]).unwrap();
                let new_key = heap.alloc_tuple(&[RawWord::small(15)]);
                let new_row = heap.alloc_tuple2(new_key, RawWord::small(2));
                assert!(table.insert_new_in_heap(heap, new_row).unwrap());
                assert_eq!(
                    (
                        table.lookup_element_in_heap(heap, keys[0], 2),
                        inserted_existing,
                        table.lookup_element_in_heap(heap, new_key, 2),
                    ),
                    (Ok(RawWord::small(1)), false, Ok(RawWord::small(2))),
                );
            })
            .unwrap();
    }

    fn assert_bag_keeps_surviving_key(select: bool) {
        let atoms = AtomTable::new();
        let wildcard = RawWord::atom(atoms.intern("_"));
        let mut owner = RegionOwner::with_capacity(128, 0);
        owner
            .with_heap_mut(|heap| {
                let key = heap.alloc_tuple(&[RawWord::small(123)]);
                let first = heap.alloc_tuple2(key, RawWord::small(10));
                let survivor = heap.alloc_tuple(&[key, RawWord::small(20), RawWord::small(30)]);
                for kind in [EtsTableType::Bag, EtsTableType::DuplicateBag] {
                    let table = EtsTable::new(kind, 1).unwrap();
                    table.insert_many_in_heap(heap, &[first, survivor]).unwrap();
                    if select {
                        let head = heap.alloc_tuple2(wildcard, RawWord::small(10));
                        let body = heap.alloc_cons(
                            RawWord::atom(dreamvm_core_word::ATOM_TRUE),
                            RawWord::nil(),
                        );
                        let clause = heap.alloc_tuple(&[head, RawWord::nil(), body]);
                        let spec = heap.alloc_cons(clause, RawWord::nil());
                        let spec =
                            CompiledMatchSpec::compile_from_heap(heap, &atoms, spec).unwrap();
                        let host = LocalProcess {
                            self_pid: RawWord::nil(),
                            node: 0,
                        };
                        assert_eq!(table.select_delete(&spec, &host), 1);
                    } else {
                        assert_eq!(table.delete_object_in_heap(heap, first), Ok(1));
                    }

                    let remaining = table.lookup_in_heap(heap, key);
                    let expected = heap.alloc_cons(survivor, RawWord::nil());
                    assert!(
                        term_eq_exact_cross(&*heap, remaining, &*heap, expected, None),
                        "{kind:?} lost the surviving row"
                    );
                    let first_key = table.first_in_heap(heap).unwrap();
                    assert!(term_eq_exact_cross(&*heap, first_key, &*heap, key, None));
                }
            })
            .unwrap();
    }

    #[test]
    fn bag_delete_object_keeps_surviving_key() {
        assert_bag_keeps_surviving_key(false);
    }

    #[test]
    fn bag_select_delete_keeps_surviving_key() {
        assert_bag_keeps_surviving_key(true);
    }

    fn assert_btree_invariants(node: &BTreeNode, is_root: bool) -> (usize, usize) {
        if !is_root {
            assert!(
                node.entries.len() >= BTREE_MIN_KEYS && node.entries.len() <= BTREE_MAX_KEYS,
                "non-root node has {} keys (expected {}..={})",
                node.entries.len(),
                BTREE_MIN_KEYS,
                BTREE_MAX_KEYS
            );
        } else {
            assert!(
                !node.entries.is_empty() && node.entries.len() <= BTREE_MAX_KEYS,
                "root node has {} keys",
                node.entries.len()
            );
        }
        if node.is_leaf() {
            assert_eq!(node.subtree_len, node.entries.len());
            return (node.entries.len(), 1);
        }
        assert_eq!(node.children.len(), node.entries.len() + 1);
        let mut total = node.entries.len();
        let mut expected_height = None;
        for child in &node.children {
            let (sz, h) = assert_btree_invariants(child, false);
            total += sz;
            match expected_height {
                None => expected_height = Some(h),
                Some(prev) => assert_eq!(prev, h, "all B-tree leaves must share depth"),
            }
        }
        assert_eq!(node.subtree_len, total);
        (total, expected_height.unwrap_or(0) + 1)
    }

    fn make_entry(owner: &mut RegionOwner, key: i64, val: i64) -> OrderedEntry {
        let mut row = None;
        let _ = owner.with_heap_mut(|h| {
            let tup = h.alloc_tuple2(RawWord::small(key), RawWord::small(val));
            row = Some(DetachedRow::from_heap_mut(h, tup).unwrap());
        });
        let row = row.unwrap();
        let key_word = row.root_tuple_element_1based(1).unwrap();
        OrderedEntry { key_word, row }
    }

    #[test]
    fn ordered_set_btree_random_insert_delete_navigation_and_ranks() {
        let base_ets = Ets::live_bytes();
        {
            let mut owner = RegionOwner::with_capacity(4096, 1024);
            let mut store = OrderedSetStore::new();
            let mut model: std::collections::BTreeMap<i64, i64> = std::collections::BTreeMap::new();

            let mut x = 13u32;
            for step in 0..1200 {
                x = x.wrapping_mul(1_103_515_245).wrapping_add(12345);
                let key = ((x >> 8) % 400) as i64 - 200;
                if step % 3 == 0 && model.contains_key(&key) {
                    let (removed, _) = owner
                        .with_heap_mut(|h| store.remove(&*h, RawWord::small(key), None))
                        .unwrap();
                    assert!(removed.is_some());
                    model.remove(&key);
                } else {
                    let val = step as i64;
                    let entry = make_entry(&mut owner, key, val);
                    let (was_new, _, _) = store.insert_delta(entry, None);
                    assert_eq!(was_new, model.insert(key, val).is_none());
                }
                assert_eq!(store.len(), model.len());
                if let Some(root) = store.root.as_ref() {
                    let (sz, _) = assert_btree_invariants(root, true);
                    assert_eq!(sz, model.len());
                }
            }

            let keys: Vec<i64> = model.keys().copied().collect();
            // Verify O(log N) rank lookup (`slot`), `first`, `last`, and forward/backward cursors.
            assert_eq!(
                store.first().and_then(|e| e.key_word.as_small()),
                keys.first().copied()
            );
            assert_eq!(
                store.last().and_then(|e| e.key_word.as_small()),
                keys.last().copied()
            );
            for (rank, &k) in keys.iter().enumerate() {
                let got = store.get_by_rank(rank).unwrap();
                assert_eq!(got.key_word.as_small(), Some(k));
                assert_eq!(
                    got.row
                        .root_tuple_element_1based(2)
                        .and_then(RawWord::as_small),
                    Some(model[&k])
                );
            }
            assert!(store.get_by_rank(keys.len()).is_none());

            // Verify `next` and `prev` on both present and absent keys.
            let _ = owner.with_heap_mut(|h| {
                for probe in -210..=210i64 {
                    let exp_next = model
                        .range((std::ops::Bound::Excluded(probe), std::ops::Bound::Unbounded))
                        .next()
                        .map(|(&k, _)| k);
                    let exp_prev = model
                        .range((std::ops::Bound::Unbounded, std::ops::Bound::Excluded(probe)))
                        .next_back()
                        .map(|(&k, _)| k);
                    assert_eq!(
                        store
                            .next_entry(&*h, RawWord::small(probe), None)
                            .and_then(|e| e.key_word.as_small()),
                        exp_next,
                        "next({probe})"
                    );
                    assert_eq!(
                        store
                            .prev_entry(&*h, RawWord::small(probe), None)
                            .and_then(|e| e.key_word.as_small()),
                        exp_prev,
                        "prev({probe})"
                    );
                }

                // Verify cursor_after forward & backward on absent and present keys.
                for probe in [-210i64, -50, 0, 50, 210] {
                    let mut fwd_cur = store.cursor_after(&*h, RawWord::small(probe), None, true);
                    let mut fwd = Vec::new();
                    while let Some(e) = fwd_cur.next_forward() {
                        fwd.push(e.key_word.as_small().unwrap());
                    }
                    let exp_fwd: Vec<i64> = keys.iter().copied().filter(|&k| k > probe).collect();
                    assert_eq!(fwd, exp_fwd);

                    let mut bwd_cur = store.cursor_after(&*h, RawWord::small(probe), None, false);
                    let mut bwd = Vec::new();
                    while let Some(e) = bwd_cur.next_backward() {
                        bwd.push(e.key_word.as_small().unwrap());
                    }
                    let exp_bwd: Vec<i64> =
                        keys.iter().copied().filter(|&k| k < probe).rev().collect();
                    assert_eq!(bwd, exp_bwd);
                }
            });

            // Remove all entries via `remove_by_rank` from alternating ends and verify invariants.
            while store.len() > 0 {
                let target = if store.len().is_multiple_of(2) {
                    store.len() / 2
                } else {
                    0
                };
                assert!(store.remove_by_rank(target).is_some());
                if let Some(root) = store.root.as_ref() {
                    let (sz, _) = assert_btree_invariants(root, true);
                    assert_eq!(sz, store.len());
                }
            }
            assert_eq!(store.len(), 0);
        }
        assert_eq!(Ets::live_bytes(), base_ets);
    }

    #[test]
    fn ordered_set_replaces_1_with_1_0_preserving_beam_arithmetic_order() {
        let atoms = Arc::new(AtomTable::with_bootstrap());
        let tab = EtsTable::with_atoms(EtsTableType::OrderedSet, 1, Arc::clone(&atoms)).unwrap();
        let mut owner = RegionOwner::with_capacity(2048, 512);
        let _ = owner.with_heap_mut(|h| {
            let a = RawWord::atom(atoms.intern("a"));
            let b = RawWord::atom(atoms.intern("b"));
            let r1 = h.alloc_tuple2(RawWord::small(1), a);
            tab.insert_in_heap(h, r1).unwrap();
            let f1 = h.alloc_float(1.0);
            let r2 = h.alloc_tuple2(f1, b);
            tab.insert_in_heap(h, r2).unwrap();
            assert_eq!(tab.len(), 1);
            // Lookup by integer 1 returns {1.0, b} (key replaced by 1.0!).
            let elem1 = tab.lookup_element_in_heap(h, RawWord::small(1), 1).unwrap();
            let elem2 = tab.lookup_element_in_heap(h, RawWord::small(1), 2).unwrap();
            assert_eq!(elem2, b);
            assert!(elem1.is_direct_ptr(), "replaced key must be float 1.0");
            let key_tail = h.object_tail(elem1, TAG_BOXED).unwrap();
            assert_eq!(key_tail[0].0 & HDR_SUBTAG_MASK, HDR_FLOAT);
            assert_eq!(f64::from_bits(key_tail[1].0), 1.0);
            // insert_new with integer 1 must return false when 1.0 is present.
            assert!(!tab.insert_new_in_heap(h, r1).unwrap());
        });
    }

    #[test]
    fn flat_immediate_tuple_overwrite_and_update_element_net_zero_ets_bytes() {
        let atoms = Arc::new(AtomTable::with_bootstrap());
        let ok = RawWord::atom(atoms.intern("ok"));
        let next = RawWord::atom(atoms.intern("next"));
        for ty in [EtsTableType::Set, EtsTableType::OrderedSet] {
            let tab = EtsTable::with_atoms(ty, 1, Arc::clone(&atoms)).unwrap();
            let mut owner = RegionOwner::with_capacity(2048, 512);
            let _ = owner.with_heap_mut(|h| {
                let row1 = h.alloc_tuple(&[RawWord::small(7), RawWord::small(10), ok]);
                tab.insert_in_heap(h, row1).unwrap();
                let ets_after_insert = Ets::live_bytes();

                // Overwriting the existing key with a same-arity flat immediate tuple reuses
                // the existing row slab in place (zero ETS byte delta).
                let row2 = h.alloc_tuple(&[RawWord::small(7), RawWord::small(20), next]);
                tab.insert_in_heap(h, row2).unwrap();
                assert_eq!(
                    Ets::live_bytes(),
                    ets_after_insert,
                    "flat immediate overwrite must not retain extra ETS bytes for {ty:?}"
                );
                assert_eq!(
                    tab.lookup_element_in_heap(h, RawWord::small(7), 2).unwrap(),
                    RawWord::small(20)
                );
                assert_eq!(
                    tab.lookup_element_in_heap(h, RawWord::small(7), 3).unwrap(),
                    next
                );

                // In-place immediate update_element also allocates zero ETS bytes.
                assert!(
                    tab.update_element_in_heap(
                        h,
                        RawWord::small(7),
                        &[(2, RawWord::small(99)), (3, ok)]
                    )
                    .unwrap()
                );
                assert_eq!(
                    Ets::live_bytes(),
                    ets_after_insert,
                    "immediate update_element must not retain extra ETS bytes for {ty:?}"
                );
                let found = tab.lookup_in_heap(h, RawWord::small(7));
                let cell = h.object_tail(found, TAG_CONS).unwrap();
                let tup = h.object_tail(cell[0], TAG_TUPLE).unwrap();
                assert_eq!(tup[1], RawWord::small(7));
                assert_eq!(tup[2], RawWord::small(99));
                assert_eq!(tup[3], ok);
            });
        }
    }

    #[test]
    fn cache_aligned_locks_and_decentralized_counters_respect_128b_alignment() {
        assert_eq!(core::mem::align_of::<CacheAlignedRwLock<SetShard>>(), 128);
        assert_eq!(core::mem::align_of::<CounterStripe>(), 128);
        assert_eq!(core::mem::size_of::<CounterStripe>(), 128);

        let base_ets = Ets::live_bytes();
        {
            let atoms = Arc::new(AtomTable::with_bootstrap());
            let tab = EtsTable::with_options(
                EtsTableType::Set,
                1,
                Some(atoms),
                EtsTableOptions {
                    private: false,
                    read_concurrency: true,
                    write_concurrency: EtsWriteConcurrency::Auto,
                    decentralized_counters: true,
                    debug_random_split_join: false,
                },
            )
            .unwrap();
            assert_eq!(tab.lock_count(), 128);
            let mut owner = RegionOwner::with_capacity(2048, 512);
            let _ = owner.with_heap_mut(|h| {
                for k in 1..=200 {
                    let r = h.alloc_tuple2(RawWord::small(k), RawWord::small(k * 10));
                    tab.insert_in_heap(h, r).unwrap();
                }
                assert_eq!(tab.len(), 200);
                assert!(tab.word_count() >= 600);
                for k in 1..=50 {
                    assert!(tab.delete_key_in_heap(h, RawWord::small(k)));
                }
                assert_eq!(tab.len(), 150);
            });
            tab.delete_all_objects();
            assert_eq!(tab.len(), 0);
            assert_eq!(tab.word_count(), 0);
        }
        assert_eq!(Ets::live_bytes(), base_ets);
    }

    #[test]
    fn catree_concurrent_split_join_navigation_and_zero_leak() {
        let base_ets = Ets::live_bytes();
        {
            let atoms = Arc::new(AtomTable::with_bootstrap());
            let tab = Arc::new(
                EtsTable::with_options(
                    EtsTableType::OrderedSet,
                    1,
                    Some(Arc::clone(&atoms)),
                    EtsTableOptions {
                        private: false,
                        read_concurrency: true,
                        write_concurrency: EtsWriteConcurrency::On,
                        decentralized_counters: true,
                        debug_random_split_join: true,
                    },
                )
                .unwrap(),
            );
            std::thread::scope(|s| {
                for tid in 0..4i64 {
                    let tab_c = Arc::clone(&tab);
                    s.spawn(move || {
                        let mut owner = RegionOwner::with_capacity(4096, 1024);
                        for i in 0..400i64 {
                            let key = tid * 1000 + (i % 150);
                            let _ = owner.with_heap_mut(|h| {
                                let tup = h.alloc_tuple2(RawWord::small(key), RawWord::small(i));
                                tab_c.insert_in_heap(h, tup).unwrap();
                                if i % 5 == 0 {
                                    let _ = tab_c.delete_key_in_heap(h, RawWord::small(key));
                                } else {
                                    let _ = tab_c.lookup_in_heap(h, RawWord::small(key));
                                }
                            });
                        }
                    });
                }
            });

            let mut owner = RegionOwner::with_capacity(8192, 1024);
            let _ = owner.with_heap_mut(|h| {
                let mut cur = tab.first_in_heap(h);
                let mut forward_keys = Vec::new();
                while let Some(k) = cur {
                    forward_keys.push(k.as_small().unwrap());
                    cur = tab.next_in_heap(h, k).unwrap();
                }
                assert_eq!(forward_keys.len(), tab.len());
                for win in forward_keys.windows(2) {
                    assert!(win[0] < win[1], "CA-tree must stay strictly sorted");
                }

                let mut bcur = tab.last_in_heap(h);
                let mut backward_keys = Vec::new();
                while let Some(k) = bcur {
                    backward_keys.push(k.as_small().unwrap());
                    bcur = tab.prev_in_heap(h, k).unwrap();
                }
                backward_keys.reverse();
                assert_eq!(backward_keys, forward_keys);
            });
        }
        assert_eq!(Ets::live_bytes(), base_ets);
    }

    #[test]
    fn take_rebases_boxed_fields_when_a_root_at_zero_row_is_not_all_immediate() {
        // A caller-built row whose root sits at index 0 but whose fields include a
        // boxed float. The bulk-list fast path must not claim it: general copying
        // has to rebase the inner pointer out of `SPACE_DETACHED`.
        let mut words: EtsWordVec = Vec::with_capacity_in(5, OriginAlloc::new());
        words.push(RawWord::tuple_header(2));
        words.push(RawWord::small(1));
        words.push(RawWord::direct(TAG_BOXED, SPACE_DETACHED, 3));
        words.push(RawWord::float_header());
        words.push(RawWord(1.0_f64.to_bits()));
        let row = DetachedRow::from_parts(
            words,
            Vec::new_in(OriginAlloc::new()),
            Vec::new_in(OriginAlloc::new()),
            RawWord::direct(TAG_TUPLE, SPACE_DETACHED, 0),
        );
        let table = EtsTable::new(EtsTableType::Set, 1).unwrap();
        table.insert_detached_row(row).unwrap();

        RegionOwner::with_capacity(128, 64)
            .with_heap_mut(|heap| {
                let list = table.take_in_heap(heap, RawWord::small(1));
                let (copied, rest) = heap
                    .object_tail(list, TAG_CONS)
                    .unwrap()
                    .split_first()
                    .map(|(&h, t)| (h, t))
                    .unwrap();
                assert!(rest.is_empty() || rest == [RawWord::NIL]);
                let tup = heap.object_tail(copied, TAG_TUPLE).unwrap();
                let boxed = tup[2];
                assert_eq!(
                    boxed.ptr_space(),
                    SPACE_YOUNG,
                    "taken row must not leak a SPACE_DETACHED pointer"
                );
                let float = heap.object_tail(boxed, TAG_BOXED).unwrap();
                assert_eq!(float[0].0 & HDR_SUBTAG_MASK, HDR_FLOAT);
                assert_eq!(f64::from_bits(float[1].0), 1.0);
            })
            .unwrap();
    }
}
