//! Generational tables for resources, magic references and native callables. The tables
//! defer finalization until the last keep is released and contain destructor panics.
//! [`BytePinSlab`] holds temporary byte slices for native calls.
//!
//! # Custody
//!
//! A slot of a [`SharedColdResourceTable`] lives while some [`ColdRef`] names it. Every
//! place that holds a copy of the handle term holds one: a process heap's
//! [`ColdCustodyTable`] (swept by GC like off-heap binaries), a message slab, an ETS
//! row, a `persistent_term` snapshot, and a Rust [`ResourceArc`]. The slot itself keeps
//! only a `Weak` back-reference, so the last `ColdRef` drop retires the slot and queues
//! its destructor on the [`PendingFinalizerQueue`], which a scheduler drains. That is
//! OTP's magic-binary lifetime: `nif_resource_dtor_prologue` (`erl_nif.c`) runs when the
//! last reference goes and schedules the destructor as scheduler aux work.
//!
//! Retiring takes a shard lock, so no `ColdRef` may drop while a shard lock is held.

use core::any::Any;
use core::fmt;
use core::ops::Deref;
use core::sync::atomic::{AtomicI64, AtomicU64, AtomicUsize, Ordering as AtomicOrd};
use std::collections::VecDeque;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Arc, Mutex, RwLock, Weak};

use dreamvm_core_word::{
    BrandWord, HDR_COLD_HANDLE, HDR_SUBTAG_MASK, HeaderSubtag, HeaderWord, RawWord, SPACE_YOUNG,
    TAG_BOXED,
};

use crate::binary::{read_binary, read_bits_be_u64};
use crate::origin_alloc::{Binary, OriginAlloc, Processes};
use crate::region::{HeapMut, TurnRead};

const NO_FREE_SLOT: u32 = u32::MAX;
const DEFAULT_PIN_PAGE_SIZE: usize = 4096;

/// Canonical `MagicRefPayload::Custom` kind tag for `binary:compile_pattern/1` (`*b"bpat"`).
pub const COMPILED_PATTERN_MAGIC_KIND: u32 = u32::from_be_bytes(*b"bpat");

/// Sub-kind stored in `HeaderWord.flags()` (`bits 7..15`) of `HDR_COLD_HANDLE` (`0x5D`).
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ColdKind {
    Resource = 1,
    MagicRef = 2,
    NativeCallable = 3,
}

impl ColdKind {
    #[inline(always)]
    pub const fn from_u8(v: u8) -> Option<Self> {
        match v {
            1 => Some(Self::Resource),
            2 => Some(Self::MagicRef),
            3 => Some(Self::NativeCallable),
            _ => None,
        }
    }
}

/// A slot coordinate and kind within its originating cold resource table.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ColdHandleId {
    pub slot_idx: u32,
    pub generation: u32,
    pub kind: ColdKind,
}

/// Builds the canonical `HDR_COLD_HANDLE` (`0x5D`) `HeaderWord` with `flags = kind` and `payload = generation`.
#[inline(always)]
pub const fn cold_handle_header(kind: ColdKind, generation: u32) -> RawWord {
    RawWord(HeaderWord::new(HeaderSubtag::ColdHandle, kind as u8, generation as u64).0)
}

/// Allocates a 2-word `HDR_COLD_HANDLE` boxed handle (`[header(kind, generation), slot_idx]`) on
/// `HeapMut` and registers custody before publishing the coordinate. That claim is for
/// the shared table that issued `cold`. GC keeps it while the heap can reach the handle.
#[inline]
pub fn alloc_cold_handle_in_heap(heap: &mut HeapMut<'_>, cold: &ColdRef) -> RawWord {
    heap.cold.insert_clone(cold);
    alloc_untracked_cold_handle_in_heap(heap, cold.id())
}

/// Writes the two handle words for `id` without registering custody.
///
/// Only for handles of an unshared [`ColdResourceTable`], whose slots have no custody and are
/// retired explicitly, or when the caller registers the carrier itself.
#[inline]
pub fn alloc_untracked_cold_handle_in_heap(heap: &mut HeapMut<'_>, id: ColdHandleId) -> RawWord {
    let hdr = cold_handle_header(id.kind, id.generation);
    let slot_word = RawWord(id.slot_idx as u64);
    let top = heap.young_top;
    if let Some(end) = top.checked_add(2)
        && let Some(dst) = heap.young.get_mut(top..end)
    {
        dst[0] = hdr;
        dst[1] = slot_word;
        heap.young_top = end;
        return RawWord::direct(TAG_BOXED, SPACE_YOUNG, top);
    }
    let ov = heap.overflow_mut();
    let idx = ov.words.len();
    ov.words.push(hdr);
    ov.words.push(slot_word);
    RawWord::overflow_ref(TAG_BOXED, idx)
}

/// Reads a coordinate from Young, Old, Literal or OverflowScratch. Resolve it against
/// its originating table. Reading the words acquires no custody.
#[inline]
pub fn read_cold_handle_in_heap(heap: &HeapMut<'_>, raw: RawWord) -> Option<ColdHandleId> {
    let tail = heap.object_tail(raw, TAG_BOXED)?;
    let pair = tail.get(..2)?;
    decode_cold_handle_words(pair[0], pair[1])
}

/// Reads a coordinate from a `TurnRead` scope without acquiring custody.
/// Resolve it against its originating table.
#[inline]
pub fn read_cold_handle<'turn>(
    read: &TurnRead<'_, 'turn>,
    word: BrandWord<'turn>,
) -> Option<ColdHandleId> {
    let w = word.raw().0;
    if (w & dreamvm_core_word::TAG_MASK) != TAG_BOXED {
        return None;
    }
    let idx = (w >> 5) as usize;
    let pair = read.space_slice(w).get(idx..idx + 2)?;
    decode_cold_handle_words(pair[0], pair[1])
}

/// Decodes a coordinate from canonical heap words without consulting or retaining its
/// originating table. Handle producers store the slot and generation as `u32` fields.
#[inline]
pub fn decode_cold_handle(obj: &[RawWord]) -> Option<ColdHandleId> {
    decode_cold_handle_words(*obj.first()?, *obj.get(1)?)
}

#[inline(always)]
const fn decode_cold_handle_words(hdr_w: RawWord, slot_w: RawWord) -> Option<ColdHandleId> {
    let hdr = hdr_w.0;
    if (hdr & HDR_SUBTAG_MASK) != HDR_COLD_HANDLE {
        return None;
    }
    let hw = HeaderWord(hdr);
    let Some(kind) = ColdKind::from_u8(hw.flags()) else {
        return None;
    };
    debug_assert!(hw.payload() <= u32::MAX as usize && slot_w.0 <= u32::MAX as u64);
    let generation = hw.payload() as u32;
    Some(ColdHandleId {
        slot_idx: slot_w.0 as u32,
        generation,
        kind,
    })
}

/// One strong claim on a [`SharedColdResourceTable`] slot.
///
/// Clones share one custody object per slot generation; when the last clone drops, the slot
/// retires (see the module docs). Dropping a `ColdRef` takes a shard lock of its table.
#[derive(Clone)]
pub struct ColdRef(Arc<ColdCustody>);

struct ColdCustody {
    id: ColdHandleId,
    backing_bytes: usize,
    table: Weak<SharedColdInner>,
}

impl Drop for ColdCustody {
    fn drop(&mut self) {
        if let Some(inner) = self.table.upgrade() {
            SharedColdResourceTable { inner }.retire(self.id.slot_idx, self.id.generation);
        }
    }
}

impl ColdRef {
    /// The handle this custody keeps alive.
    #[inline(always)]
    pub fn id(&self) -> ColdHandleId {
        self.0.id
    }

    /// Off-heap backing bytes attributed to this handle (`0` for uncharged handles).
    #[inline(always)]
    pub fn backing_bytes(&self) -> usize {
        self.0.backing_bytes
    }

    /// Identity of the owning table ([`SharedColdResourceTable::table_id`]).
    #[inline(always)]
    pub fn table_id(&self) -> usize {
        self.0.table.as_ptr() as usize
    }

    /// Whether `self` and `other` name the same slot generation of the same table.
    #[inline(always)]
    pub fn same_custody(&self, other: &ColdRef) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }

    /// Whether the owning table was dropped. Such a custody keeps nothing alive.
    #[inline]
    pub fn table_dropped(&self) -> bool {
        self.0.table.strong_count() == 0
    }

    /// Whether this custody's slot generation is still the live one in its table: false
    /// once the table retired it explicitly or was dropped. Takes a shard read lock.
    pub fn is_current(&self) -> bool {
        self.0
            .table
            .upgrade()
            .is_some_and(|inner| SharedColdResourceTable { inner }.is_live(self.0.id))
    }

    /// A locator for this custody that does not keep the slot alive.
    #[inline]
    pub fn downgrade(&self) -> WeakColdRef {
        WeakColdRef(Arc::downgrade(&self.0))
    }
}

/// A [`ColdRef`] locator that does not keep its slot alive.
///
/// [`Self::upgrade`] succeeds while some custody of the slot generation remains. Once the
/// last one drops the slot is dead and the upgrade fails, even before the slot's
/// destructor runs.
#[derive(Clone)]
pub struct WeakColdRef(Weak<ColdCustody>);

impl WeakColdRef {
    /// A new custody of the slot, or `None` once its last custody dropped.
    #[inline]
    pub fn upgrade(&self) -> Option<ColdRef> {
        self.0.upgrade().map(ColdRef)
    }

    /// Whether the last custody of the slot dropped.
    #[inline]
    pub fn is_dead(&self) -> bool {
        self.0.strong_count() == 0
    }

    /// Whether this locates the same slot generation as `cold`.
    #[inline]
    pub fn locates(&self, cold: &ColdRef) -> bool {
        core::ptr::eq(self.0.as_ptr(), Arc::as_ptr(&cold.0))
    }
}

impl fmt::Debug for WeakColdRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("WeakColdRef").finish_non_exhaustive()
    }
}

impl fmt::Debug for ColdRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("ColdRef").field(&self.0.id).finish()
    }
}

#[inline(always)]
const fn custody_key(slot_idx: u32, generation: u32) -> u64 {
    ((generation as u64) << 32) | slot_idx as u64
}

/// Projects the two canonical `u32` coordinates used for marking custody. Marking
/// retains all carriers at the coordinate, regardless of kind or table.
#[inline(always)]
pub fn cold_handle_key(obj: &[RawWord]) -> Option<(u32, u32)> {
    let hdr = obj.first()?.0;
    if (hdr & HDR_SUBTAG_MASK) != HDR_COLD_HANDLE {
        return None;
    }
    let slot = obj.get(1)?.0;
    let generation = HeaderWord(hdr).payload();
    debug_assert!(generation <= u32::MAX as usize && slot <= u32::MAX as u64);
    Some((slot as u32, generation as u32))
}

const CUSTODY_FLAG_IN_OLD: u8 = 1 << 0;
const CUSTODY_FLAG_MARKED_YOUNG: u8 = 1 << 1;
const CUSTODY_INDEX_THRESHOLD: usize = 16;

#[derive(Clone)]
struct CustodyEntry {
    key: u64,
    carrier: ColdRef,
    flags: u8,
}

#[inline(always)]
const fn fib_hash_u64(key: u64, shift: u32) -> usize {
    ((key ^ (key >> 32)).wrapping_mul(0x9E37_79B9_7F4A_7C15) >> shift) as usize
}

/// Open-addressed Fibonacci-hashed index allocated only when a process holds more than 16 handles.
struct FlatU64Index {
    /// Stores `entry_idx + 1`; `0` marks an empty slot.
    slots: Vec<u32, OriginAlloc<Processes>>,
    mask: usize,
    shift: u32,
}

impl Clone for FlatU64Index {
    fn clone(&self) -> Self {
        let mut slots = Vec::with_capacity_in(self.slots.len(), OriginAlloc::new());
        slots.extend_from_slice(&self.slots);
        Self {
            slots,
            mask: self.mask,
            shift: self.shift,
        }
    }
}

impl FlatU64Index {
    fn build(entries: &[CustodyEntry]) -> Self {
        let cap = (entries.len() * 2).next_power_of_two().max(64);
        let shift = 64 - cap.trailing_zeros();
        let mut slots: Vec<u32, OriginAlloc<Processes>> =
            Vec::with_capacity_in(cap, OriginAlloc::new());
        slots.resize(cap, 0);
        let mask = cap - 1;
        for (idx, e) in entries.iter().enumerate() {
            let mut pos = fib_hash_u64(e.key, shift) & mask;
            while slots[pos] != 0 {
                pos = (pos + 1) & mask;
            }
            slots[pos] = (idx as u32) + 1;
        }
        Self { slots, mask, shift }
    }

    #[inline]
    fn insert_entry(&mut self, key: u64, entry_idx: usize) {
        let mut pos = fib_hash_u64(key, self.shift) & self.mask;
        while self.slots[pos] != 0 {
            pos = (pos + 1) & self.mask;
        }
        self.slots[pos] = (entry_idx as u32) + 1;
    }

    #[inline]
    fn needs_grow(&self, entries_len: usize) -> bool {
        entries_len * 2 >= self.slots.len()
    }
}

/// Per-heap custody of the cold handles a process heap names, beside its `OffHeapBinTable`.
///
/// Starts without backing allocation and switches from a linear scan to an open-addressed
/// index above 16 entries. A sweep scans the retained entries to update their byte total
/// and rebuilds or discards the index after removals. The entry vector can retain capacity.
pub struct ColdCustodyTable {
    entries: Vec<CustodyEntry, OriginAlloc<Processes>>,
    index: Option<Box<FlatU64Index, OriginAlloc<Processes>>>,
    backing_bytes: usize,
}

impl Default for ColdCustodyTable {
    #[inline]
    fn default() -> Self {
        Self::new()
    }
}

impl Clone for ColdCustodyTable {
    fn clone(&self) -> Self {
        let mut entries = Vec::with_capacity_in(self.entries.len(), OriginAlloc::new());
        for e in &self.entries {
            entries.push(CustodyEntry {
                key: e.key,
                carrier: e.carrier.clone(),
                flags: e.flags & !CUSTODY_FLAG_MARKED_YOUNG,
            });
        }
        let index = self
            .index
            .as_deref()
            .map(|idx| Box::new_in(idx.clone(), OriginAlloc::new()));
        Self {
            entries,
            index,
            backing_bytes: self.backing_bytes,
        }
    }
}

impl ColdCustodyTable {
    #[inline]
    pub fn new() -> Self {
        Self {
            entries: Vec::new_in(OriginAlloc::new()),
            index: None,
            backing_bytes: 0,
        }
    }

    #[inline(always)]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    #[inline(always)]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Total physical off-heap backing bytes retained by handles in this custody table.
    #[inline(always)]
    pub fn backing_bytes(&self) -> usize {
        self.backing_bytes
    }

    /// Iterates over every live [`ColdRef`] carrier tracked by this heap.
    #[inline]
    pub fn iter_carriers(&self) -> impl Iterator<Item = &ColdRef> {
        self.entries.iter().map(|e| &e.carrier)
    }

    /// Marks every retained carrier as promoted into `SPACE_OLD` (used when compacting a
    /// resident actor into `OldSpace` for build-time snapshot capture or restore).
    #[inline]
    pub fn mark_all_in_old(&mut self) {
        for entry in &mut self.entries {
            entry.flags |= CUSTODY_FLAG_IN_OLD;
            entry.flags &= !CUSTODY_FLAG_MARKED_YOUNG;
        }
    }

    /// Exports retained coordinates in slot and generation order for snapshot capture.
    /// All carriers must belong to the table that captures these coordinates.
    #[must_use]
    pub fn export_handle_ids(&self) -> Vec<ColdHandleId> {
        let mut ids: Vec<ColdHandleId> = self.entries.iter().map(|e| e.carrier.id()).collect();
        ids.sort_unstable_by_key(|id| (id.slot_idx, id.generation));
        ids
    }

    /// Reconstructs a [`ColdCustodyTable`] from snapshot-rehydrated [`ColdRef`] carriers,
    /// marking each carrier as resident in `SPACE_OLD`.
    #[must_use]
    pub fn from_snapshot_carriers(carriers: Vec<ColdRef>) -> Self {
        let mut tbl = Self::new();
        for c in carriers {
            let id = c.id();
            let key = custody_key(id.slot_idx, id.generation);
            if !tbl.has_custody(&c) {
                tbl.push_entry(key, c);
            }
        }
        tbl.mark_all_in_old();
        tbl
    }

    #[inline]
    fn has_custody(&self, cold: &ColdRef) -> bool {
        let id = cold.id();
        self.carriers(id.slot_idx, id.generation)
            .any(|carrier| carrier.same_custody(cold))
    }

    fn push_entry(&mut self, key: u64, carrier: ColdRef) {
        self.backing_bytes = self.backing_bytes.saturating_add(carrier.backing_bytes());
        let entry_idx = self.entries.len();
        self.entries.push(CustodyEntry {
            key,
            carrier,
            flags: 0,
        });
        if let Some(idx) = self.index.as_deref_mut() {
            if idx.needs_grow(self.entries.len()) {
                *idx = FlatU64Index::build(&self.entries);
            } else {
                idx.insert_entry(key, entry_idx);
            }
        } else if self.entries.len() > CUSTODY_INDEX_THRESHOLD {
            self.index = Some(Box::new_in(
                FlatU64Index::build(&self.entries),
                OriginAlloc::new(),
            ));
        }
    }

    /// Takes custody of `cold`, deduplicating claims to the same slot generation of the same table.
    pub fn insert(&mut self, cold: ColdRef) {
        let id = cold.id();
        let key = custody_key(id.slot_idx, id.generation);
        if self.has_custody(&cold) {
            return;
        }
        self.push_entry(key, cold);
    }

    /// Takes custody of a clone of `cold` unless this heap already holds it.
    pub fn insert_clone(&mut self, cold: &ColdRef) {
        let id = cold.id();
        let key = custody_key(id.slot_idx, id.generation);
        if self.has_custody(cold) {
            return;
        }
        self.push_entry(key, cold.clone());
    }

    /// The carriers this heap holds for `(slot_idx, generation)`.
    pub fn carriers(&self, slot_idx: u32, generation: u32) -> ColdCarrierIter<'_> {
        let key = custody_key(slot_idx, generation);
        ColdCarrierIter(match self.index.as_deref() {
            Some(idx) => ColdCarrierIterInner::Indexed {
                entries: &self.entries,
                index: idx,
                key,
                pos: fib_hash_u64(key, idx.shift) & idx.mask,
                done: false,
            },
            None => ColdCarrierIterInner::Linear {
                entries: &self.entries,
                key,
                pos: 0,
            },
        })
    }

    /// Whether this heap holds custody of `(slot_idx, generation)`.
    #[inline]
    pub fn contains(&self, slot_idx: u32, generation: u32) -> bool {
        self.carriers(slot_idx, generation).next().is_some()
    }

    pub(crate) fn reset_all_marks_for_full_gc(&mut self) {
        for e in &mut self.entries {
            e.flags = 0;
        }
    }

    pub(crate) fn begin_minor_gc(&mut self) {
        for e in &mut self.entries {
            e.flags &= !CUSTODY_FLAG_MARKED_YOUNG;
        }
    }

    #[inline]
    pub(crate) fn mark_young(&mut self, slot_idx: u32, generation: u32) {
        self.mark(slot_idx, generation, CUSTODY_FLAG_MARKED_YOUNG);
    }

    #[inline]
    pub(crate) fn mark_promoted_old(&mut self, slot_idx: u32, generation: u32) {
        self.mark(slot_idx, generation, CUSTODY_FLAG_IN_OLD);
    }

    fn mark(&mut self, slot_idx: u32, generation: u32, flag: u8) {
        let key = custody_key(slot_idx, generation);
        if let Some(idx) = self.index.as_deref() {
            let mut pos = fib_hash_u64(key, idx.shift) & idx.mask;
            while let Some(&raw) = idx.slots.get(pos)
                && raw != 0
            {
                let e = &mut self.entries[(raw - 1) as usize];
                if e.key == key {
                    e.flags |= flag;
                }
                pos = (pos + 1) & idx.mask;
            }
        } else {
            for e in &mut self.entries {
                if e.key == key {
                    e.flags |= flag;
                }
            }
        }
    }

    /// Drops every entry appended after `prev_len` (used when rewinding a temporary
    /// young-generation mark with no intervening collection).
    pub(crate) fn rewind_to(&mut self, prev_len: usize) {
        if self.entries.len() <= prev_len {
            return;
        }
        while self.entries.len() > prev_len {
            if let Some(entry) = self.entries.pop() {
                self.backing_bytes = self
                    .backing_bytes
                    .saturating_sub(entry.carrier.backing_bytes());
            }
        }
        if self.entries.len() > CUSTODY_INDEX_THRESHOLD {
            self.index = Some(Box::new_in(
                FlatU64Index::build(&self.entries),
                OriginAlloc::new(),
            ));
        } else {
            self.index = None;
        }
    }

    /// Drops every young entry the collection did not mark, returning how many it dropped.
    pub(crate) fn sweep_unmarked_young(&mut self) -> usize {
        let before = self.entries.len();
        let mut kept_bytes = 0usize;
        self.entries.retain(|e| {
            let keep = (e.flags & (CUSTODY_FLAG_IN_OLD | CUSTODY_FLAG_MARKED_YOUNG)) != 0;
            if keep {
                kept_bytes = kept_bytes.saturating_add(e.carrier.backing_bytes());
            }
            keep
        });
        self.backing_bytes = kept_bytes;
        let dropped = before - self.entries.len();
        if dropped > 0 {
            if self.entries.len() > CUSTODY_INDEX_THRESHOLD {
                self.index = Some(Box::new_in(
                    FlatU64Index::build(&self.entries),
                    OriginAlloc::new(),
                ));
            } else {
                self.index = None;
            }
        }
        dropped
    }
}

/// Zero-allocation iterator over carriers matching a `(slot_idx, generation)` key.
pub struct ColdCarrierIter<'a>(ColdCarrierIterInner<'a>);

enum ColdCarrierIterInner<'a> {
    Linear {
        entries: &'a [CustodyEntry],
        key: u64,
        pos: usize,
    },
    Indexed {
        entries: &'a [CustodyEntry],
        index: &'a FlatU64Index,
        key: u64,
        pos: usize,
        done: bool,
    },
}

impl<'a> Iterator for ColdCarrierIter<'a> {
    type Item = &'a ColdRef;

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        match &mut self.0 {
            ColdCarrierIterInner::Linear { entries, key, pos } => {
                while let Some(e) = entries.get(*pos) {
                    *pos += 1;
                    if e.key == *key {
                        return Some(&e.carrier);
                    }
                }
                None
            }
            ColdCarrierIterInner::Indexed {
                entries,
                index,
                key,
                pos,
                done,
            } => {
                if *done {
                    return None;
                }
                while let Some(&raw) = index.slots.get(*pos) {
                    if raw == 0 {
                        *done = true;
                        return None;
                    }
                    *pos = (*pos + 1) & index.mask;
                    let e = &entries[(raw - 1) as usize];
                    if e.key == *key {
                        return Some(&e.carrier);
                    }
                }
                *done = true;
                None
            }
        }
    }
}

struct ResourceLifecycle {
    keep_count: AtomicUsize,
    deferred_on_keep_drop: Mutex<Option<ResourceEntry>>,
    pending_sink: Weak<Mutex<PendingFinalizerQueue>>,
}

struct KeepGuard(Arc<ResourceLifecycle>);

impl Clone for KeepGuard {
    #[inline]
    fn clone(&self) -> Self {
        self.0.keep_count.fetch_add(1, AtomicOrd::Relaxed);
        Self(Arc::clone(&self.0))
    }
}

impl Drop for KeepGuard {
    fn drop(&mut self) {
        if self.0.keep_count.fetch_sub(1, AtomicOrd::AcqRel) == 1 {
            let deferred = self
                .0
                .deferred_on_keep_drop
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .take();
            if let Some(res_entry) = deferred {
                let drop_now = res_entry.immediate_drop && res_entry.monitors.is_empty();
                let fin = PendingFinalizer {
                    kind: ColdEntry::Resource(res_entry),
                };
                let after = if drop_now {
                    AfterRetire::RunNow(fin)
                } else if let Some(sink) = self.0.pending_sink.upgrade() {
                    sink.lock().unwrap_or_else(|e| e.into_inner()).queue(fin)
                } else {
                    AfterRetire::RunNow(fin)
                };
                finish_retirement(after);
            }
        }
    }
}

/// A typed native resource holder. Table-issued holders defer finalization and
/// collection of demonitor records until the last keep drops. Shared-table holders also
/// carry a [`ColdRef`], so they keep the slot alive like a term does.
/// A clone preserves the guards present on the original.
pub struct ResourceArc<T: ?Sized + Send + Sync + 'static> {
    inner: Arc<T>,
    handle: Option<ColdHandleId>,
    keep_guard: Option<KeepGuard>,
    custody: Option<ColdRef>,
}

impl<T: ?Sized + Send + Sync + 'static + fmt::Debug> fmt::Debug for ResourceArc<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ResourceArc")
            .field("inner", &self.inner)
            .field("handle", &self.handle)
            .finish()
    }
}

impl<T: ?Sized + Send + Sync + 'static> Clone for ResourceArc<T> {
    #[inline]
    fn clone(&self) -> Self {
        Self {
            inner: Arc::clone(&self.inner),
            handle: self.handle,
            keep_guard: self.keep_guard.clone(),
            custody: self.custody.clone(),
        }
    }
}

impl<T: ?Sized + Send + Sync + 'static> Deref for ResourceArc<T> {
    type Target = T;

    #[inline(always)]
    fn deref(&self) -> &Self::Target {
        &self.inner
    }
}

impl<T: Any + Send + Sync + 'static> ResourceArc<T> {
    #[inline]
    pub fn new(value: T) -> Self {
        Self {
            inner: Arc::new(value),
            handle: None,
            keep_guard: None,
            custody: None,
        }
    }
}

impl<T: ?Sized + Send + Sync + 'static> ResourceArc<T> {
    /// Wraps a Rust allocation. The optional coordinate is metadata only. It carries
    /// neither a table keep nor custody.
    #[inline]
    pub fn from_arc(inner: Arc<T>, handle: Option<ColdHandleId>) -> Self {
        Self {
            inner,
            handle,
            keep_guard: None,
            custody: None,
        }
    }

    #[inline(always)]
    pub fn handle(&self) -> Option<ColdHandleId> {
        self.handle
    }

    /// The custody this holder keeps on its shared-table slot, if any.
    #[inline(always)]
    pub fn cold_ref(&self) -> Option<&ColdRef> {
        self.custody.as_ref()
    }

    /// Borrows the payload Arc. Cloning it only keeps the Rust allocation alive.
    #[inline(always)]
    pub fn as_arc(&self) -> &Arc<T> {
        &self.inner
    }

    #[inline(always)]
    pub fn strong_count(&self) -> usize {
        Arc::strong_count(&self.inner)
    }
}

/// Monitor registration attached to a `ColdKind::Resource` slot.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ResourceMonitor {
    pub pid_raw: RawWord,
    pub ref_raw: RawWord,
}

/// Non-resource VM magic-ref payloads stored in `ColdResourceTable` (`ColdKind::MagicRef`).
#[derive(Clone, Debug)]
pub enum MagicRefPayload {
    Counters(Arc<[AtomicI64]>),
    Atomics {
        words: Arc<[AtomicU64]>,
        signed: bool,
    },
    PersistentTerm {
        key_hash: u64,
        value: Arc<dyn Any + Send + Sync + 'static>,
    },
    Alias {
        owner_pid: RawWord,
        ref_raw: RawWord,
        explicit_unalias: bool,
    },
    Custom {
        kind_tag: u32,
        data: Arc<dyn Any + Send + Sync + 'static>,
    },
}

pub type ResourceDtor = Box<dyn FnOnce(&dyn Any) + Send>;

/// Deterministic 64-bit compile-time FNV-1a / SplitMix64 layout hasher for `#[resource]`,
/// `#[derive(Resource)]`, `#[rustler::resource_impl]`, and stateful `Service` types (`ADR 0066`).
///
/// Guarantees a non-zero output (`0` is reserved for static/built-in resources that do not
/// participate in `dylib_gen` reload checks).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LayoutHasher(u64);

impl LayoutHasher {
    const OFFSET_BASIS: u64 = 0xcbf2_9ce4_8422_2325;
    const PRIME: u64 = 0x0000_0100_0000_01b3;

    /// Starts hashing a type layout identified by its canonical `module::Type` path.
    #[inline]
    #[must_use]
    pub const fn new(type_path: &str) -> Self {
        Self(Self::OFFSET_BASIS).str(type_path)
    }

    /// Mixes raw bytes with a length prefix to distinguish adjacent field boundaries.
    #[inline]
    #[must_use]
    pub const fn bytes(mut self, bytes: &[u8]) -> Self {
        let len_le = (bytes.len() as u64).to_le_bytes();
        let mut i = 0;
        while i < len_le.len() {
            self.0 ^= len_le[i] as u64;
            self.0 = self.0.wrapping_mul(Self::PRIME);
            i += 1;
        }
        let mut j = 0;
        while j < bytes.len() {
            self.0 ^= bytes[j] as u64;
            self.0 = self.0.wrapping_mul(Self::PRIME);
            j += 1;
        }
        self
    }

    /// Mixes a UTF-8 string slice.
    #[inline]
    #[must_use]
    pub const fn str(self, s: &str) -> Self {
        self.bytes(s.as_bytes())
    }

    /// Mixes an optional compile-time environment override (e.g. AST struct signature).
    #[inline]
    #[must_use]
    pub const fn opt_str(self, opt: Option<&str>) -> Self {
        match opt {
            Some(s) => self.u64(1).str(s),
            None => self.u64(0),
        }
    }

    /// Mixes a 64-bit integer (`size_of`, `align_of`, `offset_of!`, discriminant, etc.).
    #[inline]
    #[must_use]
    pub const fn u64(mut self, v: u64) -> Self {
        let le = v.to_le_bytes();
        let mut i = 0;
        while i < le.len() {
            self.0 ^= le[i] as u64;
            self.0 = self.0.wrapping_mul(Self::PRIME);
            i += 1;
        }
        self
    }

    /// Mixes one struct or variant field `(field_name, canonical_type_tokens, byte_offset)`.
    #[inline]
    #[must_use]
    pub const fn field(self, name: &str, ty_tokens: &str, byte_offset: u64) -> Self {
        self.str(name).str(ty_tokens).u64(byte_offset)
    }

    /// Finalizes via SplitMix64 avalanche and clamps `0` to `1`.
    #[inline]
    #[must_use]
    pub const fn finish(self) -> u64 {
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^= z >> 31;
        if z == 0 { 1 } else { z }
    }
}

/// Compile-time layout fingerprint and dev `cdylib` generation recorded on a [`ColdResourceTable`]
/// resource slot (`ADR 0066`), kept strictly separate from [`ColdHandleId::generation`].
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ResourceLayoutMeta {
    /// Canonical resource type label or Rust path.
    pub type_name: &'static str,
    /// Deterministic 64-bit compatibility fingerprint (`0` for untagged static resources).
    /// Distinct layouts can have the same fingerprint.
    pub layout_hash: u64,
    /// Monotonic dev `cdylib` generation (`0` for statically linked code).
    pub dylib_gen: u32,
    /// Physical byte size of the stored payload (`0` when unspecified).
    pub size: usize,
    /// Physical byte alignment of the stored payload (`0` when unspecified).
    pub align: usize,
    /// Whether this layout belongs to a `dlopen`-loaded `cdylib` generation (`true`)
    /// rather than an in-process registration (`false`).
    pub is_cdylib: bool,
}

impl ResourceLayoutMeta {
    /// Default metadata for built-in and statically linked resources.
    pub const STATIC: Self = Self {
        type_name: "",
        layout_hash: 0,
        dylib_gen: 0,
        size: 0,
        align: 0,
        is_cdylib: false,
    };

    /// Constructs layout metadata for a typed resource without explicit size/alignment bounds.
    #[inline]
    #[must_use]
    pub const fn new(type_name: &'static str, layout_hash: u64, dylib_gen: u32) -> Self {
        Self {
            type_name,
            layout_hash,
            dylib_gen,
            size: 0,
            align: 0,
            is_cdylib: false,
        }
    }

    /// Constructs layout metadata with explicit physical `size` and `align` (`ADR 0066`).
    #[inline]
    #[must_use]
    pub const fn with_shape(
        type_name: &'static str,
        layout_hash: u64,
        dylib_gen: u32,
        size: usize,
        align: usize,
    ) -> Self {
        Self {
            type_name,
            layout_hash,
            dylib_gen,
            size,
            align,
            is_cdylib: false,
        }
    }
}

impl Default for ResourceLayoutMeta {
    #[inline]
    fn default() -> Self {
        Self::STATIC
    }
}

/// Snapshot of a live resource slot carrying non-zero dev reload metadata (`dreamvm:code_info/0,1`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LiveDevResourceSlot {
    pub handle: ColdHandleId,
    pub layout: ResourceLayoutMeta,
}

/// Typed lookup failure distinguishing retired slots, unrelated types, and stale dev-reloaded layouts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ColdResourceLookupError {
    /// Slot is empty, retired, or holds a `MagicRef` instead of a resource.
    MissingOrRetired,
    /// Slot holds a resource of an unrelated type.
    TypeMismatch {
        expected: &'static str,
        found: &'static str,
    },
    /// The logical type label matches, but layout metadata or the Rust downcast disagrees.
    StaleDevResource {
        type_name: &'static str,
        old_gen: u32,
        /// Diagnostic generation, computed as the expected generation or the stored
        /// generation plus one (saturating), whichever is greater.
        new_gen: u32,
    },
}

/// Outcome of invoking a first-class Captured Rust Fun (`ColdKind::NativeCallable`).
pub enum NativeCallableResult {
    /// Synchronous return value already allocated on `heap`.
    Returned(RawWord),
    /// Synchronous BEAM exception `(class_atom, reason_word)` allocated on `heap`.
    Raised { class_atom: u32, reason: RawWord },
    /// Explicitly closed (`FunControl::close`) or callback scope exited -> `error:callback_closed`.
    Closed,
    /// Single-shot `fun_once` already consumed -> `error:callback_consumed`.
    Consumed,
    /// Stateful `fun_mut` recursively re-entered or currently busy -> `error:callback_busy`.
    Busy,
    /// Stateful `fun_mut` previously panicked -> `error:callback_poisoned`.
    Poisoned,
    /// Remote native fun received across distribution -> `error:callback_unavailable`.
    Unavailable,
    /// Same-pid async callback (`node.fun_async` / scoped async) returning a boxed starter
    /// (`Box<dyn Any + Send>`) downcast by `dreamvm-core-exec` to suspend onto the invoking `Actor`.
    ParkAsync(Box<dyn Any + Send>),
}

/// Trait implemented by first-class Captured Rust Funs stored in `ColdResourceTable`
/// (`ColdKind::NativeCallable`).
pub trait NativeCallableObj: Send + Sync + 'static {
    /// Expected BEAM argument count (`0..=255`).
    fn arity(&self) -> u8;
    /// Monotonic 128-bit unique identifier reported in `fun_info(F, new_uniq)`.
    fn uniq(&self) -> u128;
    /// Creator local PID word reported in `fun_info(F, pid)`.
    fn creator_pid(&self) -> RawWord;
    /// Descriptive function label reported in `fun_info(F, name)`.
    fn name(&self) -> &str {
        "-native_fun-"
    }
    /// Atomically fences new admissions and releases idle captured state.
    fn close(&self);
    /// Whether this callable has been closed.
    fn is_closed(&self) -> bool;
    /// Whether invoking this callable can park the caller on a same-pid async
    /// activation (`NativeCallableResult::ParkAsync`). Checked before `invoke`
    /// so sandbox policies with `allow_reentrant_bifs == false` reject the call
    /// before decoding arguments.
    fn is_reentrant_async(&self) -> bool {
        false
    }
    /// Invokes the native callable with `args` (`args.len() == self.arity() as usize`).
    fn invoke(
        &self,
        caller_pid: RawWord,
        args: &[RawWord],
        heap: &mut crate::region::RegionOwner,
        atoms: &dreamvm_core_word::AtomTable,
        resources: &SharedColdResourceTable,
    ) -> NativeCallableResult;
}

struct ResourceEntry {
    type_name: &'static str,
    arc: Arc<dyn Any + Send + Sync + 'static>,
    dtor: Option<Mutex<ResourceDtor>>,
    monitors: Vec<ResourceMonitor>,
    lifecycle: Arc<ResourceLifecycle>,
    layout: ResourceLayoutMeta,
    immediate_drop: bool,
}

/// Typed, portable boot-time cold-resource descriptor stored in a `PrevalidatedBootImage`.
///
/// Only explicit value-reconstructible resources (`Counters`, `Atomics`, `CompiledRegex`,
/// `PrimBuffer`, `Tty`, and `binary:compile_pattern` `CompiledPattern`) are admitted into
/// `.rodata` boot snapshots; any other live `ColdEntry::Resource` (open sockets, files,
/// custom Rust/NIF resources) fails closed at capture time naming its Rust `type_name`!
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BootColdDescriptor {
    /// Striped `counters:new/2` resource (`size`, `stripes`, current logical element sums).
    Counters {
        size: usize,
        stripes: usize,
        values: Vec<i64>,
    },
    /// `atomics:new/2` array (`signed`, current `u64` words).
    Atomics { signed: bool, words: Vec<u64> },
    /// `MagicRefPayload::Counters` variant.
    MagicCounters { values: Vec<i64> },
    /// `MagicRefPayload::Atomics` variant.
    MagicAtomics { signed: bool, words: Vec<u64> },
    /// Compiled `re:mp()` regular expression (`pattern`, `caseless`/`multiline`/etc. serialized spec).
    CompiledRegex { spec_bytes: Vec<u8> },
    /// `prim_buffer` byte queue snapshot: the queued bytes and whether the `try_lock/1` lock is
    /// held, so a restored buffer answers `busy` exactly as the captured one.
    PrimBuffer { bytes: Vec<u8>, locked: bool },
    /// `prim_tty` terminal state (`unicode` mode, dimensions).
    Tty { spec_bytes: Vec<u8> },
    /// `binary:compile_pattern/1` (`bm` or `ac`) magic reference.
    CompiledPattern { is_bm: bool, patterns: Vec<Vec<u8>> },
}

/// Reason a live [`ColdHandleId`] refused build-time snapshot serialization.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ColdSnapshotError {
    /// Handle was already retired or invalid.
    DeadHandle(ColdHandleId),
    /// Live opaque `ColdEntry::Resource` with no registered [`BootColdSerializer`].
    UnsupportedResource {
        handle_id: ColdHandleId,
        type_name: &'static str,
    },
    /// Live process alias or non-portable magic ref.
    UnsupportedMagicRef {
        handle_id: ColdHandleId,
        kind: &'static str,
    },
}

/// Rehydrated cold-resource tuple returned by [`BootColdSerializer::try_rehydrate`].
pub type RehydratedBootCold = (
    Arc<dyn Any + Send + Sync + 'static>,
    Option<ResourceDtor>,
    usize,
    &'static str,
);

/// Serializes additional cold resource types for boot snapshots.
///
/// Dispatch holds the registry read lock and capture also holds the resource shard's read
/// lock. Callbacks must avoid reentry into the registry or resource table.
pub trait BootColdSerializer: Send + Sync + 'static {
    /// Inspects `any` and returns `Some(BootColdDescriptor)` if this serializer owns its concrete type.
    fn try_capture(&self, any: &(dyn Any + Send + Sync + 'static)) -> Option<BootColdDescriptor>;

    /// Reconstructs the concrete resource from `desc`, returning `(erased_arc, optional_dtor, backing_bytes, type_name)`.
    fn try_rehydrate(&self, desc: &BootColdDescriptor) -> Option<RehydratedBootCold>;
}

static BOOT_COLD_SERIALIZERS: std::sync::LazyLock<RwLock<Vec<Arc<dyn BootColdSerializer>>>> =
    std::sync::LazyLock::new(|| RwLock::new(Vec::new()));

/// Appends to the process-wide registry. Dispatch tries serializers in registration order.
/// Use a one-time guard at the registration site if it may run multiple times.
pub fn register_boot_cold_serializer(serializer: Arc<dyn BootColdSerializer>) {
    BOOT_COLD_SERIALIZERS
        .write()
        .unwrap_or_else(|e| e.into_inner())
        .push(serializer);
}

enum ColdEntry {
    Resource(ResourceEntry),
    MagicRef(MagicRefPayload),
    NativeCallable(Arc<dyn NativeCallableObj>),
}

struct ColdSlot {
    generation: u32,
    entry: Option<ColdEntry>,
    next_free: u32,
    /// Back-reference to the live generation's custody; never strong (see the module docs).
    custody: Weak<ColdCustody>,
}

/// Retired cold entry queued for deferred `O(1)`-stack, `catch_unwind`-contained teardown.
pub struct PendingFinalizer {
    kind: ColdEntry,
}

impl PendingFinalizer {
    fn is_resource(&self) -> bool {
        matches!(self.kind, ColdEntry::Resource(_))
    }

    fn take_monitors(&mut self) -> Vec<ResourceMonitor> {
        match &mut self.kind {
            ColdEntry::Resource(res) => core::mem::take(&mut res.monitors),
            ColdEntry::MagicRef(_) | ColdEntry::NativeCallable(_) => Vec::new(),
        }
    }

    fn run_destructor(self) {
        match self.kind {
            ColdEntry::Resource(mut res) => {
                if let Some(dtor_mtx) = res.dtor.take() {
                    let dtor = dtor_mtx.into_inner().unwrap_or_else(|e| e.into_inner());
                    dtor(&*res.arc);
                }
                drop(res.arc);
            }
            ColdEntry::MagicRef(payload) => drop(payload),
            ColdEntry::NativeCallable(callable) => {
                callable.close();
                drop(callable);
            }
        }
    }
}

/// Summary of a finalizer drain.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FinalizerDrainStats {
    /// Resource finalizations that completed without panicking.
    pub drained_resources: usize,
    /// Magic reference drops and native callable closures that completed without panicking.
    pub drained_magic_refs: usize,
    /// Finalizations that panicked.
    pub panicked_destructors: usize,
    /// Monitors of finalized resources. They are removed without a `down` callback, as OTP's
    /// `run_resource_dtor` (`erl_nif.c`) deletes a dying resource's monitors through
    /// `dtor_demonitor` (`erts_proc_sig_send_demonitor`) instead of firing them.
    pub demonitored: Vec<ResourceMonitor>,
}

/// What a retirement leaves to its caller once every table lock is released.
enum AfterRetire {
    /// Nothing: the entry was queued for a scheduler or deferred to its last keep.
    Done,
    /// Run this immediate-drop entry's destructor now.
    RunNow(PendingFinalizer),
    /// The table is closed, so no scheduler will run this entry: the retiring thread does.
    Closed(PendingFinalizer),
}

fn finish_retirement(after: AfterRetire) {
    match after {
        AfterRetire::Done => {}
        AfterRetire::RunNow(fin) => run_finalizer(fin),
        AfterRetire::Closed(fin) => finalize_on_this_thread(fin),
    }
}

fn run_finalizer(fin: PendingFinalizer) {
    let _ = catch_unwind(AssertUnwindSafe(move || fin.run_destructor()));
}

thread_local! {
    /// Closed-table entries this thread retired and has not finalized yet, while a batch
    /// runs on this thread.
    static CLOSED_BATCH: core::cell::RefCell<Option<VecDeque<PendingFinalizer>>> =
        const { core::cell::RefCell::new(None) };
}

/// Finalizes a closed table's entry on the thread that retired it. The first retirement
/// starts a batch and runs it until it is empty; a destructor that retires further entries
/// appends them to that batch, so a chain of linked resources finalizes in one loop
/// instead of recursing, and no thread runs another thread's entries. While this thread's
/// locals are being torn down the batch is gone, so the entry runs at once.
fn finalize_on_this_thread(fin: PendingFinalizer) {
    let mut fin = Some(fin);
    let starts_batch = CLOSED_BATCH.try_with(|batch| {
        let mut batch = batch.borrow_mut();
        match batch.as_mut() {
            Some(running) => {
                running.extend(fin.take());
                false
            }
            None => {
                *batch = Some(VecDeque::new());
                true
            }
        }
    });
    match starts_batch {
        Ok(false) => {}
        Ok(true) => {
            struct EndBatch;
            impl Drop for EndBatch {
                fn drop(&mut self) {
                    // The loop leaves the batch empty; anything left drops after it ended.
                    let rest = CLOSED_BATCH.try_with(|batch| batch.borrow_mut().take());
                    drop(rest);
                }
            }
            let _end = EndBatch;
            let mut next = fin;
            while let Some(fin) = next {
                run_finalizer(fin);
                next = CLOSED_BATCH
                    .try_with(|batch| batch.borrow_mut().as_mut().and_then(VecDeque::pop_front))
                    .ok()
                    .flatten();
            }
        }
        // The closure never ran, so the entry is still here.
        Err(_) => fin.into_iter().for_each(run_finalizer),
    }
}

/// Deferred FIFO queue of retired cold handles drained iteratively (`while let Some(...)`)
/// inside `std::panic::catch_unwind` without holding any table or heap borrow.
///
/// No scheduler drains a [`SharedColdResourceTable::close`]d queue, so it takes no more
/// entries: the thread that retires one finalizes it.
#[derive(Default)]
pub struct PendingFinalizerQueue {
    queue: VecDeque<PendingFinalizer>,
    closed: bool,
}

impl PendingFinalizerQueue {
    #[inline]
    pub fn new() -> Self {
        Self::default()
    }

    /// Queues `item` for a scheduler, or once the queue is closed hands it back for the
    /// retiring thread.
    #[inline]
    fn queue(&mut self, item: PendingFinalizer) -> AfterRetire {
        if self.closed {
            return AfterRetire::Closed(item);
        }
        self.queue.push_back(item);
        AfterRetire::Done
    }

    #[inline(always)]
    pub fn len(&self) -> usize {
        self.queue.len()
    }

    #[inline(always)]
    pub fn is_empty(&self) -> bool {
        self.queue.is_empty()
    }

    #[inline]
    pub fn push(&mut self, item: PendingFinalizer) {
        self.queue.push_back(item);
    }

    #[inline]
    pub fn pop_front(&mut self) -> Option<PendingFinalizer> {
        self.queue.pop_front()
    }

    /// Runs every queued finalizer, containing each panic. Returns the demonitor records
    /// gathered before finalization so the caller can remove the watches.
    pub fn drain_all(&mut self) -> FinalizerDrainStats {
        let mut stats = FinalizerDrainStats::default();
        while let Some(mut fin) = self.queue.pop_front() {
            let is_res = fin.is_resource();
            let mut monitors = fin.take_monitors();
            stats.demonitored.append(&mut monitors);
            let res = catch_unwind(AssertUnwindSafe(move || fin.run_destructor()));
            if res.is_err() {
                stats.panicked_destructors += 1;
            } else if is_res {
                stats.drained_resources += 1;
            } else {
                stats.drained_magic_refs += 1;
            }
        }
        stats
    }
}

impl Drop for PendingFinalizerQueue {
    fn drop(&mut self) {
        if !self.queue.is_empty() {
            let _ = self.drain_all();
        }
    }
}

static NEXT_TABLE_SEED: AtomicU64 = AtomicU64::new(1);

#[inline]
const fn splitmix64(mut z: u64) -> u64 {
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

fn next_generation_salt() -> u32 {
    let seq = NEXT_TABLE_SEED.fetch_add(1, AtomicOrd::Relaxed);
    let mixed = splitmix64(
        seq.wrapping_mul(0x9E37_79B9_7F4A_7C15)
            .wrapping_add(0xD1B5_4A32_D192_ED03),
    ) as u32;
    if mixed == 0 { 1 } else { mixed }
}

#[inline]
const fn shard_generation_salt(table_salt: u32, shard_idx: usize) -> u32 {
    let seed = (table_salt as u64)
        .wrapping_shl(32)
        .wrapping_add(((shard_idx as u64) + 1).wrapping_mul(0x9E37_79B9_7F4A_7C15));
    let mixed = splitmix64(seed) as u32;
    if mixed == 0 { 1 } else { mixed }
}

/// Unified generational table backing `HDR_COLD_HANDLE` (`0x5D`) `ResourceArc`s and `MagicRef`s.
pub struct ColdResourceTable {
    slots: Vec<ColdSlot>,
    free_head: u32,
    live_count: usize,
    initial_generation: u32,
    // A submitting keep may outlive the table's drain. The last sink owner
    // runs any items it leaves behind, after releasing the mutex.
    pending_sink: Arc<Mutex<PendingFinalizerQueue>>,
}

impl Default for ColdResourceTable {
    fn default() -> Self {
        Self::new()
    }
}

impl ColdResourceTable {
    pub fn new() -> Self {
        Self {
            slots: Vec::new(),
            free_head: NO_FREE_SLOT,
            live_count: 0,
            initial_generation: next_generation_salt(),
            pending_sink: Arc::new(Mutex::new(PendingFinalizerQueue::new())),
        }
    }

    /// Reserves backing storage for `cap` slots without initializing any slots.
    pub fn with_capacity(cap: usize) -> Self {
        Self {
            slots: Vec::with_capacity(cap),
            free_head: NO_FREE_SLOT,
            live_count: 0,
            initial_generation: next_generation_salt(),
            pending_sink: Arc::new(Mutex::new(PendingFinalizerQueue::new())),
        }
    }

    fn with_shared_sink(
        pending_sink: Arc<Mutex<PendingFinalizerQueue>>,
        initial_generation: u32,
    ) -> Self {
        Self {
            slots: Vec::new(),
            free_head: NO_FREE_SLOT,
            live_count: 0,
            initial_generation: if initial_generation == 0 {
                1
            } else {
                initial_generation
            },
            pending_sink,
        }
    }

    #[inline(always)]
    pub fn live_count(&self) -> usize {
        self.live_count
    }

    /// Counts initialized slots, including retired slots available for reuse.
    #[inline(always)]
    pub fn slot_capacity(&self) -> usize {
        self.slots.len()
    }

    #[inline]
    pub fn pending_count(&self) -> usize {
        self.pending_sink
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .len()
    }

    fn new_lifecycle(&self, initial_keeps: usize) -> Arc<ResourceLifecycle> {
        Arc::new(ResourceLifecycle {
            keep_count: AtomicUsize::new(initial_keeps),
            deferred_on_keep_drop: Mutex::new(None),
            pending_sink: Arc::downgrade(&self.pending_sink),
        })
    }

    fn alloc_entry(&mut self, kind: ColdKind, entry: ColdEntry) -> ColdHandleId {
        self.live_count += 1;
        let free_idx = self.free_head;
        if let Some(slot) = self.slots.get_mut(free_idx as usize) {
            self.free_head = slot.next_free;
            slot.next_free = NO_FREE_SLOT;
            slot.entry = Some(entry);
            ColdHandleId {
                slot_idx: free_idx,
                generation: slot.generation,
                kind,
            }
        } else {
            let slot_idx = self.slots.len() as u32;
            let generation = self.initial_generation;
            self.slots.push(ColdSlot {
                generation,
                entry: Some(entry),
                next_free: NO_FREE_SLOT,
                custody: Weak::new(),
            });
            ColdHandleId {
                slot_idx,
                generation,
                kind,
            }
        }
    }

    /// Inserts a typed resource without a custom destructor callback.
    pub fn alloc_resource<T: Any + Send + Sync + 'static>(&mut self, value: T) -> ColdHandleId {
        self.alloc_resource_with_layout(value, ResourceLayoutMeta::STATIC)
    }

    /// Inserts a typed resource that drops synchronously outside shard locks upon retirement
    /// instead of queueing onto `PendingFinalizerQueue` (for subsystem-owned handles whose
    /// `Drop` holds no nested `ColdRef`s into the same table).
    pub fn alloc_resource_immediate_drop<T: Any + Send + Sync + 'static>(
        &mut self,
        value: T,
    ) -> ColdHandleId {
        let arc: Arc<dyn Any + Send + Sync + 'static> = Arc::new(value);
        let lifecycle = self.new_lifecycle(0);
        self.alloc_entry(
            ColdKind::Resource,
            ColdEntry::Resource(ResourceEntry {
                type_name: core::any::type_name::<T>(),
                arc,
                dtor: None,
                monitors: Vec::new(),
                lifecycle,
                layout: ResourceLayoutMeta::STATIC,
                immediate_drop: true,
            }),
        )
    }

    /// Inserts a typed resource tagged with [`ResourceLayoutMeta`] (`ADR 0066`).
    pub fn alloc_resource_with_layout<T: Any + Send + Sync + 'static>(
        &mut self,
        value: T,
        layout: ResourceLayoutMeta,
    ) -> ColdHandleId {
        let arc: Arc<dyn Any + Send + Sync + 'static> = Arc::new(value);
        let lifecycle = self.new_lifecycle(0);
        self.alloc_entry(
            ColdKind::Resource,
            ColdEntry::Resource(ResourceEntry {
                type_name: core::any::type_name::<T>(),
                arc,
                dtor: None,
                monitors: Vec::new(),
                lifecycle,
                layout,
                immediate_drop: false,
            }),
        )
    }

    /// Inserts a typed resource with a `FnOnce(&dyn Any) + Send` destructor callback.
    pub fn alloc_resource_with_dtor<T: Any + Send + Sync + 'static>(
        &mut self,
        value: T,
        dtor: impl FnOnce(&dyn Any) + Send + 'static,
    ) -> ColdHandleId {
        let arc: Arc<dyn Any + Send + Sync + 'static> = Arc::new(value);
        let lifecycle = self.new_lifecycle(0);
        self.alloc_entry(
            ColdKind::Resource,
            ColdEntry::Resource(ResourceEntry {
                type_name: core::any::type_name::<T>(),
                arc,
                dtor: Some(Mutex::new(Box::new(dtor))),
                monitors: Vec::new(),
                lifecycle,
                layout: ResourceLayoutMeta::STATIC,
                immediate_drop: false,
            }),
        )
    }

    /// Registers an existing `Arc<T>` resource and returns `(ColdHandleId, ResourceArc<T>)`
    /// with an active external keep-ref guard on `ResourceArc<T>`.
    pub fn alloc_resource_arc<T: Any + Send + Sync + 'static>(
        &mut self,
        arc: Arc<T>,
        dtor: Option<ResourceDtor>,
    ) -> (ColdHandleId, ResourceArc<T>) {
        self.alloc_resource_arc_with_layout(arc, dtor, ResourceLayoutMeta::STATIC)
    }

    /// Registers an existing `Arc<T>` resource tagged with [`ResourceLayoutMeta`] (`ADR 0066`).
    pub fn alloc_resource_arc_with_layout<T: Any + Send + Sync + 'static>(
        &mut self,
        arc: Arc<T>,
        dtor: Option<ResourceDtor>,
        layout: ResourceLayoutMeta,
    ) -> (ColdHandleId, ResourceArc<T>) {
        let dyn_arc: Arc<dyn Any + Send + Sync + 'static> = Arc::clone(&arc) as _;
        let lifecycle = self.new_lifecycle(1);
        let guard = KeepGuard(Arc::clone(&lifecycle));
        let id = self.alloc_entry(
            ColdKind::Resource,
            ColdEntry::Resource(ResourceEntry {
                type_name: core::any::type_name::<T>(),
                arc: dyn_arc,
                dtor: dtor.map(Mutex::new),
                monitors: Vec::new(),
                lifecycle,
                layout,
                immediate_drop: false,
            }),
        );
        let res_arc = ResourceArc {
            inner: arc,
            handle: Some(id),
            keep_guard: Some(guard),
            custody: None,
        };
        (id, res_arc)
    }

    /// Registers an already type-erased `Arc<dyn Any + Send + Sync + 'static>` resource tagged with [`ResourceLayoutMeta`].
    pub fn alloc_erased_resource_arc_with_layout(
        &mut self,
        erased: Arc<dyn Any + Send + Sync + 'static>,
        dtor: Option<ResourceDtor>,
        layout: ResourceLayoutMeta,
    ) -> (ColdHandleId, ResourceArc<dyn Any + Send + Sync + 'static>) {
        let lifecycle = self.new_lifecycle(1);
        let guard = KeepGuard(Arc::clone(&lifecycle));
        let id = self.alloc_entry(
            ColdKind::Resource,
            ColdEntry::Resource(ResourceEntry {
                type_name: layout.type_name,
                arc: Arc::clone(&erased),
                dtor: dtor.map(Mutex::new),
                monitors: Vec::new(),
                lifecycle,
                layout,
                immediate_drop: false,
            }),
        );
        let res_arc = ResourceArc {
            inner: erased,
            handle: Some(id),
            keep_guard: Some(guard),
            custody: None,
        };
        (id, res_arc)
    }

    /// Inserts a `MagicRef` payload (`counters`, `atomics`, `persistent_term`, `alias`).
    pub fn alloc_magic_ref(&mut self, payload: MagicRefPayload) -> ColdHandleId {
        self.alloc_entry(ColdKind::MagicRef, ColdEntry::MagicRef(payload))
    }

    /// Inserts a first-class Captured Rust Fun (`ColdKind::NativeCallable`).
    pub fn alloc_native_callable(&mut self, callable: Arc<dyn NativeCallableObj>) -> ColdHandleId {
        self.alloc_entry(
            ColdKind::NativeCallable,
            ColdEntry::NativeCallable(callable),
        )
    }

    /// Looks up a `NativeCallableObj` by generational `(slot_idx, generation)`.
    #[inline]
    pub fn get_native_callable(
        &self,
        slot_idx: u32,
        generation: u32,
    ) -> Option<Arc<dyn NativeCallableObj>> {
        let slot = self.slots.get(slot_idx as usize)?;
        if slot.generation != generation {
            return None;
        }
        let Some(ColdEntry::NativeCallable(callable)) = slot.entry.as_ref() else {
            return None;
        };
        Some(Arc::clone(callable))
    }

    /// Type-checked lookup by slot and generation.
    #[inline(always)]
    pub fn get<T: Any + Send + Sync + 'static>(
        &self,
        slot_idx: u32,
        generation: u32,
    ) -> Option<&T> {
        let slot = self.slots.get(slot_idx as usize)?;
        if slot.generation != generation {
            return None;
        }
        let Some(ColdEntry::Resource(res)) = slot.entry.as_ref() else {
            return None;
        };
        res.arc.downcast_ref::<T>()
    }

    /// Non-generic lookup probe for inspecting the code generated for [`Self::get`].
    #[inline(never)]
    pub fn get_probe(&self, slot_idx: u32, generation: u32) -> Option<&u64> {
        self.get::<u64>(slot_idx, generation)
    }

    /// Borrows the erased payload of a live resource slot.
    #[inline(never)]
    pub fn get_any(
        &self,
        slot_idx: u32,
        generation: u32,
    ) -> Option<&(dyn Any + Send + Sync + 'static)> {
        let slot = self.slots.get(slot_idx as usize)?;
        if slot.generation != generation {
            return None;
        }
        let Some(ColdEntry::Resource(res)) = slot.entry.as_ref() else {
            return None;
        };
        Some(&*res.arc)
    }

    /// Type-checked lookup using a full `ColdHandleId` (verifies `kind == ColdKind::Resource`).
    #[inline(always)]
    pub fn get_handle<T: Any + Send + Sync + 'static>(&self, id: ColdHandleId) -> Option<&T> {
        if id.kind != ColdKind::Resource {
            return None;
        }
        self.get::<T>(id.slot_idx, id.generation)
    }

    /// Clones a typed holder from a live resource slot. Retirement defers finalization
    /// and collection of demonitor records until the last keep drops.
    pub fn get_resource_arc<T: Any + Send + Sync + 'static>(
        &self,
        slot_idx: u32,
        generation: u32,
    ) -> Option<ResourceArc<T>> {
        let slot = self.slots.get(slot_idx as usize)?;
        if slot.generation != generation {
            return None;
        }
        let Some(ColdEntry::Resource(res)) = slot.entry.as_ref() else {
            return None;
        };
        let typed = Arc::clone(&res.arc).downcast::<T>().ok()?;
        res.lifecycle.keep_count.fetch_add(1, AtomicOrd::Relaxed);
        let guard = KeepGuard(Arc::clone(&res.lifecycle));
        Some(ResourceArc {
            inner: typed,
            handle: Some(ColdHandleId {
                slot_idx,
                generation,
                kind: ColdKind::Resource,
            }),
            keep_guard: Some(guard),
            custody: None,
        })
    }

    /// Acquires an erased resource. It compares labels when both are present, and
    /// compares fingerprints for equal labels with two known fingerprints. It also
    /// compares size and alignment in that case when both sizes are supplied.
    /// Typed access still requires a successful `Any` downcast or a reborrower registered
    /// for that resource type.
    pub fn get_erased_resource_arc_checked_layout(
        &self,
        slot_idx: u32,
        generation: u32,
        expected: ResourceLayoutMeta,
    ) -> Result<
        (
            ResourceArc<dyn Any + Send + Sync + 'static>,
            ResourceLayoutMeta,
        ),
        ColdResourceLookupError,
    > {
        let res = self.resource_entry_checked(slot_idx, generation, expected)?;
        res.lifecycle.keep_count.fetch_add(1, AtomicOrd::Relaxed);
        let guard = KeepGuard(Arc::clone(&res.lifecycle));
        Ok((
            ResourceArc {
                inner: Arc::clone(&res.arc),
                handle: Some(ColdHandleId {
                    slot_idx,
                    generation,
                    kind: ColdKind::Resource,
                }),
                keep_guard: Some(guard),
                custody: None,
            },
            res.layout,
        ))
    }

    fn resource_entry_checked(
        &self,
        slot_idx: u32,
        generation: u32,
        expected: ResourceLayoutMeta,
    ) -> Result<&ResourceEntry, ColdResourceLookupError> {
        let slot = self
            .slots
            .get(slot_idx as usize)
            .ok_or(ColdResourceLookupError::MissingOrRetired)?;
        if slot.generation != generation {
            return Err(ColdResourceLookupError::MissingOrRetired);
        }
        let Some(ColdEntry::Resource(res)) = slot.entry.as_ref() else {
            return Err(ColdResourceLookupError::MissingOrRetired);
        };
        if !res.layout.type_name.is_empty()
            && !expected.type_name.is_empty()
            && res.layout.type_name != expected.type_name
        {
            return Err(ColdResourceLookupError::TypeMismatch {
                expected: expected.type_name,
                found: res.layout.type_name,
            });
        }
        if res.layout.layout_hash != 0 && expected.layout_hash != 0 {
            let shape_mismatch = res.layout.size != 0
                && expected.size != 0
                && (res.layout.size != expected.size || res.layout.align != expected.align);
            let cdylib_gen_mismatch = res.layout.is_cdylib
                && expected.is_cdylib
                && res.layout.dylib_gen != expected.dylib_gen;
            if res.layout.type_name == expected.type_name
                && (res.layout.layout_hash != expected.layout_hash
                    || shape_mismatch
                    || cdylib_gen_mismatch)
            {
                let new_gen = expected
                    .dylib_gen
                    .max(res.layout.dylib_gen.saturating_add(1));
                return Err(ColdResourceLookupError::StaleDevResource {
                    type_name: res.layout.type_name,
                    old_gen: res.layout.dylib_gen,
                    new_gen,
                });
            }
        }
        Ok(res)
    }

    /// Layout-checked `ResourceArc<T>` lookup (`ADR 0066`): verifies `layout_hash` before
    /// `Any::downcast` so a struct layout edit across `dreamvm dev` generations returns
    /// [`ColdResourceLookupError::StaleDevResource`] instead of casting incompatible memory.
    pub fn get_resource_arc_checked_layout<T: Any + Send + Sync + 'static>(
        &self,
        slot_idx: u32,
        generation: u32,
        expected: ResourceLayoutMeta,
    ) -> Result<ResourceArc<T>, ColdResourceLookupError> {
        let (erased, layout) =
            self.get_erased_resource_arc_checked_layout(slot_idx, generation, expected)?;
        let ResourceArc {
            inner,
            handle,
            keep_guard,
            custody,
        } = erased;
        let Ok(typed) = inner.downcast::<T>() else {
            if !layout.type_name.is_empty() && layout.type_name == expected.type_name {
                let new_gen = expected.dylib_gen.max(layout.dylib_gen.saturating_add(1));
                return Err(ColdResourceLookupError::StaleDevResource {
                    type_name: layout.type_name,
                    old_gen: layout.dylib_gen,
                    new_gen,
                });
            }
            return Err(ColdResourceLookupError::TypeMismatch {
                expected: expected.type_name,
                found: layout.type_name,
            });
        };
        Ok(ResourceArc {
            inner: typed,
            handle,
            keep_guard,
            custody,
        })
    }

    /// Reads the [`ResourceLayoutMeta`] recorded on a live resource slot, if any.
    #[must_use]
    pub fn resource_layout(&self, slot_idx: u32, generation: u32) -> Option<ResourceLayoutMeta> {
        let slot = self.slots.get(slot_idx as usize)?;
        if slot.generation != generation {
            return None;
        }
        match slot.entry.as_ref()? {
            ColdEntry::Resource(res) => Some(res.layout),
            ColdEntry::MagicRef(_) | ColdEntry::NativeCallable(_) => None,
        }
    }

    /// Snapshots all live resource slots carrying non-zero `layout_hash` or `dylib_gen`.
    #[must_use]
    pub fn live_dev_resources(&self) -> Vec<LiveDevResourceSlot> {
        let mut out = Vec::new();
        for (idx, slot) in self.slots.iter().enumerate() {
            if let Some(ColdEntry::Resource(res)) = slot.entry.as_ref()
                && (res.layout.layout_hash != 0 || res.layout.dylib_gen != 0)
            {
                out.push(LiveDevResourceSlot {
                    handle: ColdHandleId {
                        slot_idx: idx as u32,
                        generation: slot.generation,
                        kind: ColdKind::Resource,
                    },
                    layout: res.layout,
                });
            }
        }
        out
    }

    /// Looks up a `MagicRef` payload by generational `(slot_idx, generation)`.
    #[inline(always)]
    pub fn get_magic_ref(&self, slot_idx: u32, generation: u32) -> Option<&MagicRefPayload> {
        let slot = self.slots.get(slot_idx as usize)?;
        if slot.generation != generation {
            return None;
        }
        let Some(ColdEntry::MagicRef(payload)) = slot.entry.as_ref() else {
            return None;
        };
        Some(payload)
    }

    /// Registers a `ResourceMonitor` `(pid_raw, ref_raw)` hook on a live resource slot.
    pub fn add_monitor(
        &mut self,
        slot_idx: u32,
        generation: u32,
        monitor: ResourceMonitor,
    ) -> bool {
        let Some(slot) = self.slots.get_mut(slot_idx as usize) else {
            return false;
        };
        if slot.generation != generation {
            return false;
        }
        let Some(ColdEntry::Resource(res)) = slot.entry.as_mut() else {
            return false;
        };
        res.monitors.push(monitor);
        true
    }

    /// Removes the monitor matching `ref_raw` from a live resource slot.
    pub fn remove_monitor(&mut self, slot_idx: u32, generation: u32, ref_raw: RawWord) -> bool {
        let Some(slot) = self.slots.get_mut(slot_idx as usize) else {
            return false;
        };
        if slot.generation != generation {
            return false;
        }
        let Some(ColdEntry::Resource(res)) = slot.entry.as_mut() else {
            return false;
        };
        if let Some(pos) = res.monitors.iter().position(|m| m.ref_raw == ref_raw) {
            res.monitors.swap_remove(pos);
            true
        } else {
            false
        }
    }

    /// The custody back-reference of the live `(slot_idx, generation)` of `kind`.
    fn custody_of(
        &self,
        slot_idx: u32,
        generation: u32,
        kind: ColdKind,
    ) -> Option<Weak<ColdCustody>> {
        let slot = self.slots.get(slot_idx as usize)?;
        let live_kind = match slot.entry.as_ref()? {
            ColdEntry::Resource(_) => ColdKind::Resource,
            ColdEntry::MagicRef(_) => ColdKind::MagicRef,
            ColdEntry::NativeCallable(_) => ColdKind::NativeCallable,
        };
        (slot.generation == generation && live_kind == kind).then(|| slot.custody.clone())
    }

    fn enqueue_or_defer_retired_entry(&self, entry: ColdEntry) -> AfterRetire {
        match entry {
            ColdEntry::Resource(res) => {
                if res.lifecycle.keep_count.load(AtomicOrd::Acquire) > 0 {
                    let lc = Arc::clone(&res.lifecycle);
                    let mut deferred = lc
                        .deferred_on_keep_drop
                        .lock()
                        .unwrap_or_else(|e| e.into_inner());
                    if lc.keep_count.load(AtomicOrd::Acquire) > 0 {
                        *deferred = Some(res);
                        return AfterRetire::Done;
                    }
                    drop(deferred);
                }
                if res.immediate_drop && res.monitors.is_empty() {
                    return AfterRetire::RunNow(PendingFinalizer {
                        kind: ColdEntry::Resource(res),
                    });
                }
                self.pending_sink
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .queue(PendingFinalizer {
                        kind: ColdEntry::Resource(res),
                    })
            }
            ColdEntry::MagicRef(payload) => self
                .pending_sink
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .queue(PendingFinalizer {
                    kind: ColdEntry::MagicRef(payload),
                }),
            ColdEntry::NativeCallable(callable) => self
                .pending_sink
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .queue(PendingFinalizer {
                    kind: ColdEntry::NativeCallable(callable),
                }),
        }
    }

    fn retire_extracting_immediate(
        &mut self,
        slot_idx: u32,
        generation: u32,
    ) -> (bool, AfterRetire) {
        let Some(slot) = self.slots.get_mut(slot_idx as usize) else {
            return (false, AfterRetire::Done);
        };
        if slot.generation != generation {
            return (false, AfterRetire::Done);
        }
        let Some(entry) = slot.entry.take() else {
            return (false, AfterRetire::Done);
        };
        let next_gen = slot.generation.wrapping_add(1);
        slot.generation = if next_gen == 0 { 1 } else { next_gen };
        slot.custody = Weak::new();
        slot.next_free = self.free_head;
        self.free_head = slot_idx;
        self.live_count -= 1;
        (true, self.enqueue_or_defer_retired_entry(entry))
    }

    fn retire_handle_extracting_immediate(&mut self, id: ColdHandleId) -> (bool, AfterRetire) {
        let Some(slot) = self.slots.get(id.slot_idx as usize) else {
            return (false, AfterRetire::Done);
        };
        let expected_match = match slot.entry.as_ref() {
            Some(ColdEntry::Resource(_)) => id.kind == ColdKind::Resource,
            Some(ColdEntry::MagicRef(_)) => id.kind == ColdKind::MagicRef,
            Some(ColdEntry::NativeCallable(_)) => id.kind == ColdKind::NativeCallable,
            None => false,
        };
        if !expected_match {
            return (false, AfterRetire::Done);
        }
        self.retire_extracting_immediate(id.slot_idx, id.generation)
    }

    /// Retires the slot and recycles its coordinate under a new generation.
    /// The payload is queued for finalization or dropped synchronously for an immediate-drop
    /// resource with no monitors. A live keep defers either action until the last holder drops.
    pub fn retire(&mut self, slot_idx: u32, generation: u32) -> bool {
        let (retired, after) = self.retire_extracting_immediate(slot_idx, generation);
        finish_retirement(after);
        retired
    }

    /// Retires a handle by `ColdHandleId` (checks kind and generation).
    pub fn retire_handle(&mut self, id: ColdHandleId) -> bool {
        let (retired, after) = self.retire_handle_extracting_immediate(id);
        finish_retirement(after);
        retired
    }

    /// Extracts ready items into a `PendingFinalizerQueue` (preserving the shared sink for any
    /// still-live `ResourceArc<T>` keep-refs) so the caller can drop all table/heap borrows
    /// before running destructors.
    pub fn take_pending(&mut self) -> PendingFinalizerQueue {
        let mut sink = self.pending_sink.lock().unwrap_or_else(|e| e.into_inner());
        PendingFinalizerQueue {
            queue: core::mem::take(&mut sink.queue),
            closed: false,
        }
    }

    /// Pops one retired entry from the internal `PendingFinalizerQueue`.
    #[inline]
    pub fn pop_pending(&mut self) -> Option<PendingFinalizer> {
        self.pending_sink
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .pop_front()
    }

    /// Extracts and iteratively drains all ready pending finalizers inside `catch_unwind`.
    pub fn drain_finalizers(&mut self) -> FinalizerDrainStats {
        let mut queue = self.take_pending();
        queue.drain_all()
    }
}

impl Drop for ColdResourceTable {
    fn drop(&mut self) {
        for slot in core::mem::take(&mut self.slots) {
            if let Some(entry) = slot.entry {
                finish_retirement(self.enqueue_or_defer_retired_entry(entry));
            }
        }
        let mut queue = self.take_pending();
        let _ = queue.drain_all();
    }
}

const SHARED_COLD_SHARD_BITS: u32 = 5;
const SHARED_COLD_SHARDS: usize = 1 << SHARED_COLD_SHARD_BITS;
const SHARED_COLD_SHARD_MASK: u32 = (SHARED_COLD_SHARDS as u32) - 1;

#[repr(align(64))]
struct ColdShard(RwLock<ColdResourceTable>);

// Debug builds count the table callbacks (`with_resource`, `with_magic_ref`) running on
// this thread. A callback holds a shard read guard, so any shard acquisition from inside
// one, read or write, can deadlock behind a queued writer.
#[cfg(debug_assertions)]
thread_local! {
    static CALLBACK_DEPTH: core::cell::Cell<u32> = const { core::cell::Cell::new(0) };
}

/// Marks the current thread as inside a table callback until dropped (debug builds only).
struct CallbackScope;

impl CallbackScope {
    #[inline(always)]
    fn enter() -> Self {
        #[cfg(debug_assertions)]
        CALLBACK_DEPTH.with(|depth| depth.set(depth.get() + 1));
        Self
    }
}

impl Drop for CallbackScope {
    #[inline(always)]
    fn drop(&mut self) {
        #[cfg(debug_assertions)]
        CALLBACK_DEPTH.with(|depth| depth.set(depth.get() - 1));
    }
}

impl ColdShard {
    #[inline(always)]
    fn read(&self) -> std::sync::RwLockReadGuard<'_, ColdResourceTable> {
        Self::assert_outside_callback();
        self.0.read().unwrap_or_else(|e| e.into_inner())
    }

    #[inline(always)]
    fn write(&self) -> std::sync::RwLockWriteGuard<'_, ColdResourceTable> {
        Self::assert_outside_callback();
        self.0.write().unwrap_or_else(|e| e.into_inner())
    }

    #[inline(always)]
    fn assert_outside_callback() {
        #[cfg(debug_assertions)]
        CALLBACK_DEPTH.with(|depth| {
            assert_eq!(
                depth.get(),
                0,
                "a cold-table callback entered a cold table shard, which deadlocks behind a queued writer"
            );
        });
    }
}

struct SharedColdInner {
    next_shard: AtomicUsize,
    pending_sink: Arc<Mutex<PendingFinalizerQueue>>,
    live_callables: Mutex<Vec<Weak<dyn NativeCallableObj>>>,
    shards: [ColdShard; SHARED_COLD_SHARDS],
}

impl Default for SharedColdInner {
    fn default() -> Self {
        let pending_sink = Arc::new(Mutex::new(PendingFinalizerQueue::new()));
        let table_salt = next_generation_salt();
        let shards = core::array::from_fn(|shard_idx| {
            ColdShard(RwLock::new(ColdResourceTable::with_shared_sink(
                Arc::clone(&pending_sink),
                shard_generation_salt(table_salt, shard_idx),
            )))
        });
        Self {
            next_shard: AtomicUsize::new(0),
            pending_sink,
            live_callables: Mutex::new(Vec::new()),
            shards,
        }
    }
}

/// Thread-safe 32-shard `RwLock` wrapper around `ColdResourceTable` whose `drain_finalizers`
/// releases all shard locks before running each destructor, allowing destructors to retire
/// linked resources iteratively in `O(1)` stack space without deadlocking.
#[derive(Default, Clone)]
pub struct SharedColdResourceTable {
    inner: Arc<SharedColdInner>,
}

impl SharedColdResourceTable {
    pub fn new() -> Self {
        Self {
            inner: Arc::new(SharedColdInner::default()),
        }
    }

    #[inline(always)]
    pub fn table_id(&self) -> usize {
        Arc::as_ptr(&self.inner) as usize
    }

    #[inline(always)]
    fn pick_alloc_shard(&self) -> usize {
        self.inner.next_shard.fetch_add(1, AtomicOrd::Relaxed) & (SHARED_COLD_SHARDS - 1)
    }

    #[inline(always)]
    const fn encode_slot(shard_idx: usize, local_slot: u32) -> u32 {
        assert!(local_slot <= (u32::MAX >> SHARED_COLD_SHARD_BITS));
        (local_slot << SHARED_COLD_SHARD_BITS) | (shard_idx as u32)
    }

    #[inline(always)]
    const fn decode_slot(slot_idx: u32) -> (usize, u32) {
        (
            (slot_idx & SHARED_COLD_SHARD_MASK) as usize,
            slot_idx >> SHARED_COLD_SHARD_BITS,
        )
    }

    /// Sums the live counts observed across shards, each read independently.
    pub fn live_count(&self) -> usize {
        self.inner
            .shards
            .iter()
            .map(|s| s.read().live_count())
            .sum()
    }

    /// Sums initialized slots across shards, each read independently.
    pub fn slot_capacity(&self) -> usize {
        self.inner
            .shards
            .iter()
            .map(|s| s.read().slot_capacity())
            .sum()
    }

    pub fn pending_count(&self) -> usize {
        self.inner
            .pending_sink
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .len()
    }

    /// Allocates in a round-robin shard and returns the slot's first custody.
    fn alloc_with(
        &self,
        backing_bytes: usize,
        alloc: impl FnOnce(&mut ColdResourceTable) -> ColdHandleId,
    ) -> ColdRef {
        let shard_idx = self.pick_alloc_shard();
        let mut shard = self.inner.shards[shard_idx].write();
        let mut id = alloc(&mut shard);
        let local_slot = id.slot_idx;
        id.slot_idx = Self::encode_slot(shard_idx, local_slot);
        let cold = ColdRef(Arc::new(ColdCustody {
            id,
            backing_bytes,
            table: Arc::downgrade(&self.inner),
        }));
        if let Some(slot) = shard.slots.get_mut(local_slot as usize) {
            slot.custody = Arc::downgrade(&cold.0);
        }
        cold
    }

    pub fn alloc_resource<T: Any + Send + Sync + 'static>(&self, value: T) -> ColdRef {
        self.alloc_with(0, |shard| shard.alloc_resource(value))
    }

    /// Allocates a resource slot that drops synchronously outside all shard locks when retired
    /// (instead of queueing onto `PendingFinalizerQueue`), for subsystem-owned entries whose
    /// `Drop` holds no nested `ColdRef`s into this table.
    pub fn alloc_resource_immediate_drop<T: Any + Send + Sync + 'static>(
        &self,
        value: T,
    ) -> ColdRef {
        self.alloc_with(0, |shard| shard.alloc_resource_immediate_drop(value))
    }

    pub fn alloc_resource_with_dtor<T: Any + Send + Sync + 'static>(
        &self,
        value: T,
        dtor: impl FnOnce(&dyn Any) + Send + 'static,
    ) -> ColdRef {
        self.alloc_with(0, |shard| shard.alloc_resource_with_dtor(value, dtor))
    }

    /// Allocates a resource slot and returns its custody with a keep-counted holder that also
    /// carries the custody.
    pub fn alloc_resource_arc<T: Any + Send + Sync + 'static>(
        &self,
        arc: Arc<T>,
        dtor: Option<ResourceDtor>,
    ) -> (ColdRef, ResourceArc<T>) {
        self.alloc_resource_arc_sized(arc, dtor, 0)
    }

    /// Allocates a resource slot carrying `backing_bytes` of off-heap shared backing memory,
    /// plus a per-entry estimate of slot, lifecycle and custody storage when
    /// `backing_bytes > 0`. The estimate excludes spare capacity in the shard vector.
    pub fn alloc_resource_arc_sized<T: Any + Send + Sync + 'static>(
        &self,
        arc: Arc<T>,
        dtor: Option<ResourceDtor>,
        backing_bytes: usize,
    ) -> (ColdRef, ResourceArc<T>) {
        self.alloc_resource_arc_sized_with_layout(
            arc,
            dtor,
            backing_bytes,
            ResourceLayoutMeta::STATIC,
        )
    }

    /// Allocates a sized resource slot tagged with [`ResourceLayoutMeta`] (`ADR 0066`).
    pub fn alloc_resource_arc_sized_with_layout<T: Any + Send + Sync + 'static>(
        &self,
        arc: Arc<T>,
        dtor: Option<ResourceDtor>,
        backing_bytes: usize,
        layout: ResourceLayoutMeta,
    ) -> (ColdRef, ResourceArc<T>) {
        let total_backing = sized_resource_backing(backing_bytes);
        let mut res_arc = None;
        let cold = self.alloc_with(total_backing, |shard| {
            let (id, arc) = shard.alloc_resource_arc_with_layout(arc, dtor, layout);
            res_arc = Some(arc);
            id
        });
        let mut res_arc = res_arc.expect("alloc_resource_arc returns a holder");
        res_arc.handle = Some(cold.id());
        res_arc.custody = Some(cold.clone());
        (cold, res_arc)
    }

    /// Allocates a sized type-erased resource slot tagged with [`ResourceLayoutMeta`] (`ADR 0066`).
    pub fn alloc_erased_resource_arc_sized_with_layout(
        &self,
        erased: Arc<dyn Any + Send + Sync + 'static>,
        dtor: Option<ResourceDtor>,
        backing_bytes: usize,
        layout: ResourceLayoutMeta,
    ) -> (ColdRef, ResourceArc<dyn Any + Send + Sync + 'static>) {
        let total_backing = sized_resource_backing(backing_bytes);
        let mut res_arc = None;
        let cold = self.alloc_with(total_backing, |shard| {
            let (id, arc) = shard.alloc_erased_resource_arc_with_layout(erased, dtor, layout);
            res_arc = Some(arc);
            id
        });
        let mut res_arc = res_arc.expect("alloc_erased_resource_arc returns a holder");
        res_arc.handle = Some(cold.id());
        res_arc.custody = Some(cold.clone());
        (cold, res_arc)
    }

    pub fn alloc_magic_ref(&self, payload: MagicRefPayload) -> ColdRef {
        self.alloc_with(0, |shard| shard.alloc_magic_ref(payload))
    }

    /// Allocates a `ColdKind::NativeCallable` slot and registers a weak reference so VM teardown
    /// can fence any remaining closures (`Fun -> OwnedTerm -> Fun` cycle breaker).
    pub fn alloc_native_callable(&self, callable: Arc<dyn NativeCallableObj>) -> ColdRef {
        let weak = Arc::downgrade(&callable);
        {
            let mut list = self
                .inner
                .live_callables
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if list.len() >= 256 && list.len() == list.capacity() {
                list.retain(|w| w.strong_count() > 0);
            }
            list.push(weak);
        }
        self.alloc_with(0, |shard| shard.alloc_native_callable(callable))
    }

    /// Clones the `Arc<dyn NativeCallableObj>` out of `(slot_idx, generation)` without holding a shard lock across invocation.
    #[inline]
    pub fn get_native_callable(
        &self,
        slot_idx: u32,
        generation: u32,
    ) -> Option<Arc<dyn NativeCallableObj>> {
        let (shard_idx, local_slot) = Self::decode_slot(slot_idx);
        let guard = self.inner.shards[shard_idx].read();
        guard.get_native_callable(local_slot, generation)
    }

    /// Closes the registered native callables during VM shutdown. Stop callable
    /// publishers before fencing so the drained registry stays empty.
    pub fn fence_all_native_callables(&self) {
        let upgraded: Vec<Arc<dyn NativeCallableObj>> = {
            let mut list = self
                .inner
                .live_callables
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            list.drain(..).filter_map(|w| w.upgrade()).collect()
        };
        for c in upgraded {
            c.close();
        }
    }

    /// Whether some custody still keeps the handle `id` alive: a term, a detached carrier, or a
    /// Rust holder. This is OTP's "reference count above zero" for a resource.
    pub fn is_live(&self, id: ColdHandleId) -> bool {
        let (shard_idx, local_slot) = Self::decode_slot(id.slot_idx);
        self.inner.shards[shard_idx]
            .read()
            .custody_of(local_slot, id.generation, id.kind)
            .is_some_and(|weak| weak.strong_count() > 0)
    }

    /// A new custody of the live handle `id`, or `None` once it retired (its generation moved on
    /// or its last custody dropped).
    pub fn custody(&self, id: ColdHandleId) -> Option<ColdRef> {
        let (shard_idx, local_slot) = Self::decode_slot(id.slot_idx);
        let weak =
            self.inner.shards[shard_idx]
                .read()
                .custody_of(local_slot, id.generation, id.kind)?;
        // Upgrade after the read lock is released: no `ColdRef` may drop under a shard lock.
        weak.upgrade().map(ColdRef)
    }

    /// Runs `f` on the magic reference payload under the shard read lock.
    /// The callback must not enter any cold table or drop custody claims; debug builds
    /// panic when it enters a shard.
    #[inline]
    pub fn with_magic_ref<R>(
        &self,
        slot_idx: u32,
        generation: u32,
        f: impl FnOnce(&MagicRefPayload) -> R,
    ) -> Option<R> {
        let (shard_idx, local_slot) = Self::decode_slot(slot_idx);
        let guard = self.inner.shards[shard_idx].read();
        let payload = guard.get_magic_ref(local_slot, generation)?;
        let _scope = CallbackScope::enter();
        Some(f(payload))
    }

    /// Runs `f` on the typed payload under the shard read lock.
    /// The callback must not enter any cold table or drop custody claims; debug builds
    /// panic when it enters a shard.
    #[inline]
    pub fn with_resource<T: Any + Send + Sync + 'static, R>(
        &self,
        slot_idx: u32,
        generation: u32,
        f: impl FnOnce(&T) -> R,
    ) -> Option<R> {
        let (shard_idx, local_slot) = Self::decode_slot(slot_idx);
        let guard = self.inner.shards[shard_idx].read();
        let val = guard.get::<T>(local_slot, generation)?;
        let _scope = CallbackScope::enter();
        Some(f(val))
    }

    /// Runs a short read after checking the resource's generation, layout and Rust type.
    /// The callback runs under the shard read lock and must leave resource custody intact.
    #[doc(hidden)]
    pub fn with_resource_checked_layout<T: Any + Send + Sync, R>(
        &self,
        id: ColdHandleId,
        expected: ResourceLayoutMeta,
        f: impl FnOnce(&T) -> R,
    ) -> Option<R> {
        if id.kind != ColdKind::Resource {
            return None;
        }
        let (shard_idx, local_slot) = Self::decode_slot(id.slot_idx);
        let guard = self.inner.shards[shard_idx].read();
        let entry = guard
            .resource_entry_checked(local_slot, id.generation, expected)
            .ok()?;
        let val = entry.arc.downcast_ref::<T>()?;
        let _scope = CallbackScope::enter();
        Some(f(val))
    }

    /// Acquires a typed resource and its shared-table custody in one lookup.
    #[inline]
    pub fn get_resource_arc<T: Any + Send + Sync + 'static>(
        &self,
        slot_idx: u32,
        generation: u32,
    ) -> Option<ResourceArc<T>> {
        let (shard_idx, local_slot) = Self::decode_slot(slot_idx);
        let (mut res_arc, weak) = {
            let shard = self.inner.shards[shard_idx].read();
            let res_arc = shard.get_resource_arc::<T>(local_slot, generation)?;
            let weak = shard.custody_of(local_slot, generation, ColdKind::Resource);
            (res_arc, weak)
        };
        res_arc.handle = Some(ColdHandleId {
            slot_idx,
            generation,
            kind: ColdKind::Resource,
        });
        res_arc.custody = Some(ColdRef(weak?.upgrade()?));
        Some(res_arc)
    }

    /// Acquires an erased resource and its custody. See
    /// [`ColdResourceTable::get_erased_resource_arc_checked_layout`] for metadata checks.
    pub fn get_erased_resource_arc_checked_layout(
        &self,
        slot_idx: u32,
        generation: u32,
        expected: ResourceLayoutMeta,
    ) -> Result<
        (
            ResourceArc<dyn Any + Send + Sync + 'static>,
            ResourceLayoutMeta,
        ),
        ColdResourceLookupError,
    > {
        let (shard_idx, local_slot) = Self::decode_slot(slot_idx);
        let ((mut res_arc, layout), weak) = {
            let shard = self.inner.shards[shard_idx].read();
            let pair =
                shard.get_erased_resource_arc_checked_layout(local_slot, generation, expected)?;
            let weak = shard.custody_of(local_slot, generation, ColdKind::Resource);
            (pair, weak)
        };
        res_arc.handle = Some(ColdHandleId {
            slot_idx,
            generation,
            kind: ColdKind::Resource,
        });
        res_arc.custody = Some(ColdRef(
            weak.and_then(|w| w.upgrade())
                .ok_or(ColdResourceLookupError::MissingOrRetired)?,
        ));
        Ok((res_arc, layout))
    }

    /// Acquires a resource and its custody after metadata checks and a typed downcast.
    pub fn get_resource_arc_checked_layout<T: Any + Send + Sync + 'static>(
        &self,
        slot_idx: u32,
        generation: u32,
        expected: ResourceLayoutMeta,
    ) -> Result<ResourceArc<T>, ColdResourceLookupError> {
        let (shard_idx, local_slot) = Self::decode_slot(slot_idx);
        let (mut res_arc, weak) = {
            let shard = self.inner.shards[shard_idx].read();
            let res_arc =
                shard.get_resource_arc_checked_layout::<T>(local_slot, generation, expected)?;
            let weak = shard.custody_of(local_slot, generation, ColdKind::Resource);
            (res_arc, weak)
        };
        res_arc.handle = Some(ColdHandleId {
            slot_idx,
            generation,
            kind: ColdKind::Resource,
        });
        res_arc.custody = Some(ColdRef(
            weak.and_then(|w| w.upgrade())
                .ok_or(ColdResourceLookupError::MissingOrRetired)?,
        ));
        Ok(res_arc)
    }

    /// Collects live resource slots with non-zero dev reload metadata, reading each shard independently.
    #[must_use]
    pub fn live_dev_resources(&self) -> Vec<LiveDevResourceSlot> {
        let mut out = Vec::new();
        for (shard_idx, shard) in self.inner.shards.iter().enumerate() {
            let guard = shard.read();
            for mut item in guard.live_dev_resources() {
                item.handle.slot_idx = Self::encode_slot(shard_idx, item.handle.slot_idx);
                out.push(item);
            }
        }
        out
    }

    pub fn add_monitor(&self, slot_idx: u32, generation: u32, monitor: ResourceMonitor) -> bool {
        let (shard_idx, local_slot) = Self::decode_slot(slot_idx);
        self.inner.shards[shard_idx]
            .write()
            .add_monitor(local_slot, generation, monitor)
    }

    pub fn remove_monitor(&self, slot_idx: u32, generation: u32, ref_raw: RawWord) -> bool {
        let (shard_idx, local_slot) = Self::decode_slot(slot_idx);
        self.inner.shards[shard_idx]
            .write()
            .remove_monitor(local_slot, generation, ref_raw)
    }

    pub fn retire(&self, slot_idx: u32, generation: u32) -> bool {
        let (shard_idx, local_slot) = Self::decode_slot(slot_idx);
        let (retired, after) = self.inner.shards[shard_idx]
            .write()
            .retire_extracting_immediate(local_slot, generation);
        finish_retirement(after);
        retired
    }

    pub fn retire_handle(&self, mut id: ColdHandleId) -> bool {
        let (shard_idx, local_slot) = Self::decode_slot(id.slot_idx);
        id.slot_idx = local_slot;
        let (retired, after) = self.inner.shards[shard_idx]
            .write()
            .retire_handle_extracting_immediate(id);
        finish_retirement(after);
        retired
    }

    fn pop_one_pending(&self) -> Option<PendingFinalizer> {
        self.inner
            .pending_sink
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .pop_front()
    }

    /// Closes the table when the VM that owns it shuts down. Runs the pending finalizers
    /// now; from then on no scheduler drains the table, so the thread that retires an entry,
    /// such as a Rust handle dropping its last custody after the VM stopped, finalizes it.
    /// A destructor that retires further entries adds them to that thread's running batch.
    pub fn close(&self) -> FinalizerDrainStats {
        self.inner
            .pending_sink
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .closed = true;
        self.drain_finalizers()
    }

    /// Drains all pending finalizers (and any linked resources retired by those finalizers)
    /// iteratively in `O(1)` stack space, holding zero locks during each `catch_unwind` call.
    pub fn drain_finalizers(&self) -> FinalizerDrainStats {
        self.drain_finalizers_up_to(usize::MAX)
    }

    /// [`Self::drain_finalizers`] that runs at most `limit` finalizers and leaves the rest
    /// pending for a later drain.
    pub fn drain_finalizers_up_to(&self, limit: usize) -> FinalizerDrainStats {
        let mut stats = FinalizerDrainStats::default();
        for _ in 0..limit {
            let Some(mut fin) = self.pop_one_pending() else {
                break;
            };
            let is_res = fin.is_resource();
            let mut monitors = fin.take_monitors();
            stats.demonitored.append(&mut monitors);
            let res = catch_unwind(AssertUnwindSafe(move || fin.run_destructor()));
            if res.is_err() {
                stats.panicked_destructors += 1;
            } else if is_res {
                stats.drained_resources += 1;
            } else {
                stats.drained_magic_refs += 1;
            }
        }
        stats
    }

    /// Captures a portable [`BootColdDescriptor`] for a live `id`, failing closed with
    /// [`ColdSnapshotError::UnsupportedResource`] naming the concrete Rust `type_name` if the
    /// slot holds an unserializable `ColdEntry::Resource` (e.g. open socket, file, or custom NIF).
    /// The caller supplies a coordinate from this table and quiesces external payload
    /// mutation for a consistent snapshot of resources such as atomics and counters.
    pub fn capture_boot_descriptor(
        &self,
        id: ColdHandleId,
    ) -> Result<BootColdDescriptor, ColdSnapshotError> {
        let (shard_idx, local_slot) = Self::decode_slot(id.slot_idx);
        let guard = self.inner.shards[shard_idx].read();
        let Some(slot) = guard.slots.get(local_slot as usize) else {
            return Err(ColdSnapshotError::DeadHandle(id));
        };
        if slot.generation != id.generation {
            return Err(ColdSnapshotError::DeadHandle(id));
        }
        let Some(entry) = slot.entry.as_ref() else {
            return Err(ColdSnapshotError::DeadHandle(id));
        };
        match entry {
            ColdEntry::MagicRef(payload) => match payload {
                MagicRefPayload::Counters(arr) => Ok(BootColdDescriptor::MagicCounters {
                    values: arr.iter().map(|a| a.load(AtomicOrd::Acquire)).collect(),
                }),
                MagicRefPayload::Atomics { words, signed } => {
                    Ok(BootColdDescriptor::MagicAtomics {
                        signed: *signed,
                        words: words.iter().map(|w| w.load(AtomicOrd::Acquire)).collect(),
                    })
                }
                MagicRefPayload::Custom { data, .. } => {
                    let serializers = BOOT_COLD_SERIALIZERS
                        .read()
                        .unwrap_or_else(|e| e.into_inner());
                    for s in serializers.iter() {
                        if let Some(desc) = s.try_capture(&**data) {
                            return Ok(desc);
                        }
                    }
                    Err(ColdSnapshotError::UnsupportedMagicRef {
                        handle_id: id,
                        kind: "Custom",
                    })
                }
                MagicRefPayload::Alias { .. } => Err(ColdSnapshotError::UnsupportedMagicRef {
                    handle_id: id,
                    kind: "Alias",
                }),
                MagicRefPayload::PersistentTerm { .. } => {
                    Err(ColdSnapshotError::UnsupportedMagicRef {
                        handle_id: id,
                        kind: "PersistentTerm",
                    })
                }
            },
            ColdEntry::Resource(res) => {
                let serializers = BOOT_COLD_SERIALIZERS
                    .read()
                    .unwrap_or_else(|e| e.into_inner());
                for s in serializers.iter() {
                    if let Some(desc) = s.try_capture(&*res.arc) {
                        return Ok(desc);
                    }
                }
                Err(ColdSnapshotError::UnsupportedResource {
                    handle_id: id,
                    type_name: res.type_name,
                })
            }
            ColdEntry::NativeCallable(_) => Err(ColdSnapshotError::UnsupportedResource {
                handle_id: id,
                type_name: "NativeCallable",
            }),
        }
    }

    /// Pre-rehydrates an immutable [`BootColdDescriptor`] (`CompiledRegex` or `CompiledPattern`)
    /// once so snapshot templates can clone the resulting `Arc` in `O(1)` across restores.
    #[must_use]
    pub fn precompile_immutable_boot_descriptor(
        desc: &BootColdDescriptor,
    ) -> Option<(Arc<dyn Any + Send + Sync>, usize, &'static str)> {
        if !matches!(
            desc,
            BootColdDescriptor::CompiledRegex { .. } | BootColdDescriptor::CompiledPattern { .. }
        ) {
            return None;
        }
        let serializers = BOOT_COLD_SERIALIZERS
            .read()
            .unwrap_or_else(|e| e.into_inner());
        for s in serializers.iter() {
            if let Some((arc, dtor, bytes, type_name)) = s.try_rehydrate(desc) {
                if dtor.is_none() {
                    return Some((arc, bytes, type_name));
                }
                return None;
            }
        }
        None
    }

    /// Inserts a pre-rehydrated immutable cold resource or `CompiledPattern` `MagicRef` at the
    /// exact `(slot_idx, generation)` in `self` without re-running descriptor compilation.
    /// Use during exclusive population of a fresh table. The kind must match the
    /// precompiled payload and any occupied coordinate must name this same resource.
    pub fn restore_cached_immutable_at(
        &self,
        id: ColdHandleId,
        arc: Arc<dyn Any + Send + Sync>,
        backing_bytes: usize,
        type_name: &'static str,
    ) -> ColdRef {
        if let Some(existing) = self.custody(id) {
            return existing;
        }
        let entry = if id.kind == ColdKind::MagicRef {
            ColdEntry::MagicRef(MagicRefPayload::Custom {
                kind_tag: COMPILED_PATTERN_MAGIC_KIND,
                data: arc,
            })
        } else {
            let lifecycle = Arc::new(ResourceLifecycle {
                keep_count: AtomicUsize::new(0),
                deferred_on_keep_drop: Mutex::new(None),
                pending_sink: Arc::downgrade(&self.inner.pending_sink),
            });
            ColdEntry::Resource(ResourceEntry {
                type_name,
                arc,
                dtor: None,
                monitors: Vec::new(),
                lifecycle,
                layout: ResourceLayoutMeta::new(type_name, 0, 0),
                immediate_drop: false,
            })
        };
        self.insert_restored_entry_at(id, entry, backing_bytes)
    }

    /// Rehydrates `desc` at the exact slot and generation so existing heap and
    /// literal words resolve without rewriting. Use during exclusive population of a
    /// fresh table, with a matching descriptor kind and no conflicting live slot.
    /// A sparse artifact can initialize slots up to its highest coordinate in each
    /// shard. Reusing an initialized slot can require a free-list scan.
    pub fn restore_boot_descriptor_at(
        &self,
        id: ColdHandleId,
        desc: &BootColdDescriptor,
    ) -> Option<ColdRef> {
        if let Some(existing) = self.custody(id) {
            return Some(existing);
        }
        let (entry, backing_bytes) = match desc {
            BootColdDescriptor::MagicCounters { values } => {
                let arr: Vec<AtomicI64> = values.iter().map(|&v| AtomicI64::new(v)).collect();
                (
                    ColdEntry::MagicRef(MagicRefPayload::Counters(arr.into())),
                    0usize,
                )
            }
            BootColdDescriptor::MagicAtomics { signed, words } => {
                let arr: Vec<AtomicU64> = words.iter().map(|&v| AtomicU64::new(v)).collect();
                (
                    ColdEntry::MagicRef(MagicRefPayload::Atomics {
                        words: arr.into(),
                        signed: *signed,
                    }),
                    0usize,
                )
            }
            _ => {
                let serializers = BOOT_COLD_SERIALIZERS
                    .read()
                    .unwrap_or_else(|e| e.into_inner());
                let mut found = None;
                for s in serializers.iter() {
                    if let Some(rehydrated) = s.try_rehydrate(desc) {
                        found = Some(rehydrated);
                        break;
                    }
                }
                let (arc, dtor, bytes, type_name) = found?;
                if id.kind == ColdKind::MagicRef {
                    // `CompiledPattern` uses `MagicRefPayload::Custom`.
                    (
                        ColdEntry::MagicRef(MagicRefPayload::Custom {
                            kind_tag: COMPILED_PATTERN_MAGIC_KIND,
                            data: arc,
                        }),
                        bytes,
                    )
                } else {
                    let lifecycle = Arc::new(ResourceLifecycle {
                        keep_count: AtomicUsize::new(0),
                        deferred_on_keep_drop: Mutex::new(None),
                        pending_sink: Arc::downgrade(&self.inner.pending_sink),
                    });
                    (
                        ColdEntry::Resource(ResourceEntry {
                            type_name,
                            arc,
                            dtor: dtor.map(Mutex::new),
                            monitors: Vec::new(),
                            lifecycle,
                            layout: ResourceLayoutMeta::new(type_name, 0, 0),
                            immediate_drop: false,
                        }),
                        bytes,
                    )
                }
            }
        };

        Some(self.insert_restored_entry_at(id, entry, backing_bytes))
    }

    fn insert_restored_entry_at(
        &self,
        id: ColdHandleId,
        entry: ColdEntry,
        backing_bytes: usize,
    ) -> ColdRef {
        let (shard_idx, local_slot) = Self::decode_slot(id.slot_idx);
        let mut shard = self.inner.shards[shard_idx].write();
        let target_idx = local_slot as usize;
        while shard.slots.len() <= target_idx {
            let idx_u32 = shard.slots.len() as u32;
            let free_head = shard.free_head;
            let init_gen = shard.initial_generation;
            shard.slots.push(ColdSlot {
                generation: init_gen,
                entry: None,
                next_free: free_head,
                custody: Weak::new(),
            });
            shard.free_head = idx_u32;
        }
        // Unlink `local_slot` from `shard.free_head` chain if present.
        if shard.slots[target_idx].entry.is_none() {
            if shard.free_head == local_slot {
                shard.free_head = shard.slots[target_idx].next_free;
            } else {
                let mut prev = shard.free_head;
                while prev != NO_FREE_SLOT {
                    let next = shard.slots[prev as usize].next_free;
                    if next == local_slot {
                        shard.slots[prev as usize].next_free = shard.slots[target_idx].next_free;
                        break;
                    }
                    prev = next;
                }
            }
            shard.live_count += 1;
        }
        let cold = ColdRef(Arc::new(ColdCustody {
            id,
            backing_bytes,
            table: Arc::downgrade(&self.inner),
        }));
        shard.slots[target_idx] = ColdSlot {
            generation: id.generation,
            entry: Some(entry),
            next_free: NO_FREE_SLOT,
            custody: Arc::downgrade(&cold.0),
        };
        cold
    }
}

fn sized_resource_backing(backing_bytes: usize) -> usize {
    if backing_bytes == 0 {
        return 0;
    }
    const ENTRY_OVERHEAD: usize = core::mem::size_of::<ColdSlot>()
        + 4 * core::mem::size_of::<usize>()
        + core::mem::size_of::<ResourceLifecycle>()
        + core::mem::size_of::<ColdCustody>();
    backing_bytes.saturating_add(ENTRY_OVERHEAD)
}

// ============================================================================
// Call-Scoped `BytePinSlab` (`OriginAlloc<Binary>`) for Zero-Unsafe `Binary<'call>`
// ============================================================================

struct PinPage {
    buf: Box<[u8], OriginAlloc<Binary>>,
    used: usize,
}

/// Opaque handle referencing a byte slice pinned inside a `BytePinSlab`.
///
/// A handle is only meaningful against the same live slab that produced it: `clear` (and
/// `Drop`) release the pages a handle points into, so a stale handle resolves to `None`
/// or, after the pages are reused for new pins, to different bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PinHandle {
    page_idx: u32,
    start: u32,
    len: u32,
}

/// Result of pinning a BEAM binary for a `'call`: either zero-copy into `OffHeapBinTable`
/// or materialized inside `BytePinSlab`.
///
/// Both variants borrow from context the producer owns: a `BorrowedRefc` reads through the
/// producing turn's bin table (`TurnRead`), a `Slab` handle through its `BytePinSlab`.
/// Resolve against exactly those.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PinnedBin {
    BorrowedRefc {
        bin_id: u32,
        start: usize,
        len: usize,
    },
    Slab(PinHandle),
}

/// Call-scoped arena backed by chunked `Box<[u8], OriginAlloc<Binary>>` pages that pins
/// materialized `HeapBin` or bit-unaligned `SubBin` slices for the `'call` lifetime with
/// `0` `unsafe` and releases all slab-owned `OriginAlloc<Binary>` backing pages on `Drop`.
pub struct BytePinSlab {
    pages: Vec<PinPage>,
    page_size: usize,
    total_pinned_bytes: usize,
}

impl Default for BytePinSlab {
    fn default() -> Self {
        Self::new()
    }
}

impl BytePinSlab {
    #[inline]
    pub fn new() -> Self {
        Self::with_page_size(DEFAULT_PIN_PAGE_SIZE)
    }

    #[inline]
    pub fn with_page_size(page_size: usize) -> Self {
        Self {
            pages: Vec::new(),
            page_size: page_size.max(64),
            total_pinned_bytes: 0,
        }
    }

    #[inline(always)]
    pub fn total_pinned_bytes(&self) -> usize {
        self.total_pinned_bytes
    }

    #[inline(always)]
    pub fn page_count(&self) -> usize {
        self.pages.len()
    }

    pub fn allocated_page_bytes(&self) -> usize {
        self.pages.iter().map(|p| p.buf.len()).sum()
    }

    /// Drops all backing `OriginAlloc<Binary>` pages immediately.
    pub fn clear(&mut self) {
        self.pages.clear();
        self.total_pinned_bytes = 0;
    }

    fn alloc_slice_mut(&mut self, len: usize) -> (u32, u32) {
        if len == 0 {
            return (u32::MAX, 0);
        }
        if let Some((idx, page)) = self
            .pages
            .iter_mut()
            .enumerate()
            .rev()
            .find(|(_, p)| p.buf.len().saturating_sub(p.used) >= len)
        {
            let start = page.used;
            page.used = start + len;
            self.total_pinned_bytes += len;
            return (idx as u32, start as u32);
        }
        let alloc_len = self.page_size.max(len);
        let mut vec: Vec<u8, OriginAlloc<Binary>> =
            Vec::with_capacity_in(alloc_len, OriginAlloc::new());
        vec.resize(alloc_len, 0);
        let page_idx = self.pages.len() as u32;
        self.pages.push(PinPage {
            buf: vec.into_boxed_slice(),
            used: len,
        });
        self.total_pinned_bytes += len;
        (page_idx, 0)
    }

    /// Pins `bytes` into the slab and returns a `PinHandle` resolvable via `get(&self, handle)`.
    pub fn pin_slot(&mut self, bytes: &[u8]) -> PinHandle {
        let len = bytes.len();
        if len == 0 {
            return PinHandle {
                page_idx: u32::MAX,
                start: 0,
                len: 0,
            };
        }
        let (page_idx, start) = self.alloc_slice_mut(len);
        let s = start as usize;
        if let Some(dst) = self
            .pages
            .get_mut(page_idx as usize)
            .and_then(|p| p.buf.get_mut(s..s + len))
        {
            dst.copy_from_slice(bytes);
        }
        PinHandle {
            page_idx,
            start,
            len: len as u32,
        }
    }

    /// Resolves a `PinHandle` to an immutable `&[u8]` tied to `&self`.
    #[inline(always)]
    pub fn get(&self, handle: PinHandle) -> Option<&[u8]> {
        if handle.len == 0 {
            return Some(&[]);
        }
        let page = self.pages.get(handle.page_idx as usize)?;
        let start = handle.start as usize;
        let end = start.checked_add(handle.len as usize)?;
        page.buf.get(start..end)
    }

    /// Convenience single-argument pin returning `&'a [u8]` directly.
    #[inline]
    pub fn pin<'a>(&'a mut self, bytes: &[u8]) -> &'a [u8] {
        let handle = self.pin_slot(bytes);
        self.get(handle).unwrap_or(&[])
    }

    /// Pins any byte-sized BEAM binary (`RefcBin`, `HeapBin`, aligned `SubBin`, or unaligned
    /// byte-multiple `SubBin` with `bit_len_rem == 0 && bit_off_rem != 0`) as a `PinnedBin`.
    /// `RefcBin` and byte-aligned `SubBin` over `RefcBin` incur zero byte copies!
    pub fn pin_bin_handle<'turn>(
        &mut self,
        read: &TurnRead<'_, 'turn>,
        word: BrandWord<'turn>,
    ) -> Option<PinnedBin> {
        let w = word.raw().0;
        if (w & dreamvm_core_word::TAG_MASK) != TAG_BOXED {
            return None;
        }
        let idx = (w >> 5) as usize;
        let tail = read.space_slice(w).get(idx..)?;
        let hdr = tail.first()?.0;
        match hdr & HDR_SUBTAG_MASK {
            dreamvm_core_word::HDR_REFC_BIN => {
                let len = RawWord::header_payload(hdr);
                let bin_id = tail.get(1)?.0 as u32;
                let _ = read.bins().get_slice(bin_id, len)?;
                Some(PinnedBin::BorrowedRefc {
                    bin_id,
                    start: 0,
                    len,
                })
            }
            dreamvm_core_word::HDR_SUB_BIN => {
                let sub = tail.get(..4)?;
                let (bit_len_rem, bit_off_rem) = RawWord::sub_bin_rem_bits(hdr);
                if bit_len_rem != 0 {
                    return None;
                }
                let byte_off = sub[2].0 as usize;
                let byte_len = sub[3].0 as usize;
                if bit_off_rem == 0 {
                    let orig = sub[1].0;
                    if (orig & dreamvm_core_word::TAG_MASK) == TAG_BOXED {
                        let orig_tail = read.space_slice(orig).get((orig >> 5) as usize..)?;
                        let orig_hdr = orig_tail.first()?.0;
                        if (orig_hdr & HDR_SUBTAG_MASK) == dreamvm_core_word::HDR_REFC_BIN {
                            let total = RawWord::header_payload(orig_hdr);
                            if byte_off.checked_add(byte_len)? > total {
                                return None;
                            }
                            let bin_id = orig_tail.get(1)?.0 as u32;
                            let _ = read.bins().get_slice(bin_id, total)?;
                            return Some(PinnedBin::BorrowedRefc {
                                bin_id,
                                start: byte_off,
                                len: byte_len,
                            });
                        }
                    }
                    let view = read_binary(read, word)?;
                    return Some(PinnedBin::Slab(self.pin_slot(view.as_slice())));
                }
                if byte_len == 0 {
                    return Some(PinnedBin::Slab(self.pin_slot(&[])));
                }
                // Slab bytes are reserved up front; the per-byte bit reads below have no
                // rollback, so a failed window leaves the reserved bytes pinned until this
                // slab is dropped or cleared.
                let (page_idx, start) = self.alloc_slice_mut(byte_len);
                let s = start as usize;
                let dst = self
                    .pages
                    .get_mut(page_idx as usize)
                    .and_then(|p| p.buf.get_mut(s..s + byte_len))?;
                for (i, slot) in dst.iter_mut().enumerate() {
                    let b = read_bits_be_u64(read, word, i * 8, 8)? as u8;
                    *slot = b;
                }
                Some(PinnedBin::Slab(PinHandle {
                    page_idx,
                    start,
                    len: byte_len as u32,
                }))
            }
            dreamvm_core_word::HDR_HEAP_BIN => {
                let view = read_binary(read, word)?;
                Some(PinnedBin::Slab(self.pin_slot(view.as_slice())))
            }
            _ => None,
        }
    }

    /// Resolves a previously pinned `PinnedBin` to `&'a [u8]` simultaneously for any number of handles.
    ///
    /// A `BorrowedRefc` reads through the given `read` and a `Slab` handle through `self`,
    /// so keep both the slab and the read context to the ones that produced the pin.
    #[inline]
    pub fn resolve_bin<'a, 'turn>(
        &'a self,
        read: &'a TurnRead<'a, 'turn>,
        pinned: PinnedBin,
    ) -> Option<&'a [u8]> {
        match pinned {
            PinnedBin::BorrowedRefc { bin_id, start, len } => {
                let end = start.checked_add(len)?;
                let full = read.bins().get_slice(bin_id, end)?;
                full.get(start..end)
            }
            PinnedBin::Slab(handle) => self.get(handle),
        }
    }

    /// Single-call convenience materializer returning `&'a [u8]` for `RefcBin`, `HeapBin`, or
    /// aligned/unaligned `SubBin`.
    pub fn materialize_bin<'a, 'turn>(
        &'a mut self,
        read: &'a TurnRead<'a, 'turn>,
        word: BrandWord<'turn>,
    ) -> Option<&'a [u8]> {
        let pinned = self.pin_bin_handle(read, word)?;
        self.resolve_bin(read, pinned)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicBool;

    #[test]
    #[cfg(debug_assertions)]
    fn a_callback_entering_a_shard_panics_in_debug_builds() {
        let table = SharedColdResourceTable::new();
        let other = SharedColdResourceTable::new();
        let cold = table.alloc_resource(1_u64);
        let id = cold.id();
        let counters = table.alloc_magic_ref(MagicRefPayload::Counters(Arc::from([])));
        // Even a read of another table can deadlock behind that table's queued writer.
        let entered = catch_unwind(AssertUnwindSafe(|| {
            table.with_resource::<u64, _>(id.slot_idx, id.generation, |_| other.live_count())
        }));
        assert!(entered.is_err());
        let entered = catch_unwind(AssertUnwindSafe(|| {
            let id = counters.id();
            table.with_magic_ref(id.slot_idx, id.generation, |_| table.is_live(id))
        }));
        assert!(entered.is_err());
        // The scope unwound with the panic, so later acquisitions are allowed.
        assert!(table.is_live(id));
        assert_eq!(
            table.with_resource::<u64, _>(id.slot_idx, id.generation, |v| *v),
            Some(1)
        );
    }

    #[test]
    fn immediate_drop_panics_are_contained_during_table_teardown() {
        struct PanicsOnDrop;

        impl Drop for PanicsOnDrop {
            fn drop(&mut self) {
                panic!("immediate resource drop");
            }
        }

        let mut table = ColdResourceTable::new();
        table.alloc_resource_immediate_drop(PanicsOnDrop);
        assert!(catch_unwind(AssertUnwindSafe(|| drop(table))).is_ok());
    }

    #[test]
    fn shared_resource_lookup_requires_live_custody() {
        let table = SharedColdResourceTable::new();
        let cold = table.alloc_resource(42u64);
        let id = cold.id();
        let (shard, slot) = SharedColdResourceTable::decode_slot(id.slot_idx);
        // Model the interval after the last strong claim is gone and before
        // its destructor can acquire the shard lock to retire the slot.
        table.inner.shards[shard].write().slots[slot as usize].custody = Weak::new();

        assert!(
            table
                .get_resource_arc::<u64>(id.slot_idx, id.generation)
                .is_none()
        );
        assert!(matches!(
            table.get_resource_arc_checked_layout::<u64>(
                id.slot_idx,
                id.generation,
                ResourceLayoutMeta::STATIC,
            ),
            Err(ColdResourceLookupError::MissingOrRetired)
        ));
        assert!(matches!(
            table.get_erased_resource_arc_checked_layout(
                id.slot_idx,
                id.generation,
                ResourceLayoutMeta::STATIC,
            ),
            Err(ColdResourceLookupError::MissingOrRetired)
        ));
    }

    #[test]
    fn take_pending_hands_retired_finalizers_to_the_caller() {
        let called = Arc::new(core::sync::atomic::AtomicUsize::new(0));
        let mut table = ColdResourceTable::new();
        let counter = called.clone();
        let id = table.alloc_resource_with_dtor((), move |_| {
            counter.fetch_add(1, AtomicOrd::Relaxed);
        });
        // Retirement queues the destructor; the table's own teardown must not run it.
        assert!(table.retire(id.slot_idx, id.generation));
        assert_eq!(table.pending_count(), 1);

        // `take_pending` hands the queue to the caller, so dropping the table first
        // leaves the destructor unrun and only dropping the extracted queue runs it,
        // exactly once.
        let queue = table.take_pending();
        assert_eq!(table.pending_count(), 0);
        drop(table);
        assert_eq!(called.load(AtomicOrd::Relaxed), 0);
        drop(queue);
        assert_eq!(called.load(AtomicOrd::Relaxed), 1);
    }

    #[test]
    fn late_submission_runs_after_table_teardown() {
        let called = Arc::new(AtomicBool::new(false));
        let mut table = ColdResourceTable::new();
        let flag = called.clone();
        let id = table.alloc_resource_with_dtor((), move |_| {
            assert!(!flag.swap(true, AtomicOrd::Relaxed));
        });
        let kept = table
            .get_resource_arc::<()>(id.slot_idx, id.generation)
            .unwrap();
        let lifecycle = Arc::clone(&kept.keep_guard.as_ref().unwrap().0);
        // Hold the upgraded sink across the terminal drain, as a last keep
        // can do when it submits a deferred destructor during teardown.
        let sink = lifecycle.pending_sink.upgrade().unwrap();
        drop(table);
        drop(kept);
        drop(sink);
        assert!(called.load(AtomicOrd::Relaxed));
    }

    #[test]
    fn a_closed_table_finalizes_a_long_linked_chain_iteratively() {
        struct Link {
            _child: Option<ColdRef>,
            drops: Arc<AtomicUsize>,
        }
        impl Drop for Link {
            fn drop(&mut self) {
                self.drops.fetch_add(1, AtomicOrd::SeqCst);
            }
        }

        const LINKS: usize = 5_000;
        // A recursive finalizer would need far more stack than this for the chain.
        let worker = std::thread::Builder::new()
            .stack_size(256 * 1024)
            .spawn(|| {
                let drops = Arc::new(AtomicUsize::new(0));
                let table = SharedColdResourceTable::new();
                let mut head: Option<ColdRef> = None;
                for _ in 0..LINKS {
                    head = Some(table.alloc_resource(Link {
                        _child: head.take(),
                        drops: Arc::clone(&drops),
                    }));
                }
                table.close();
                drop(head);
                (drops.load(AtomicOrd::SeqCst), table.pending_count())
            })
            .expect("spawn the small-stack worker");
        assert_eq!(worker.join().expect("no stack overflow"), (LINKS, 0));
    }

    #[test]
    fn a_closed_table_never_runs_another_threads_entry() {
        use std::sync::mpsc::channel;
        use std::time::Duration;
        const WAIT: Duration = Duration::from_secs(10);

        let table = SharedColdResourceTable::new();
        table.close();
        let (a_in_x, b_may_start) = channel();
        let (y_retired, x_may_return) = channel();
        let (a_done, z_may_return) = channel();
        let ran_y_on = Arc::new(Mutex::new(None));
        let record = Arc::clone(&ran_y_on);
        let y = table.alloc_resource_with_dtor((), move |_| {
            *record.lock().unwrap() = Some(std::thread::current().id());
        });
        // A finalizes X and, once B has retired Y, goes back for more work.
        let x = table.alloc_resource_with_dtor((), move |_| {
            a_in_x.send(()).unwrap();
            x_may_return.recv_timeout(WAIT).expect("B retires Y");
        });
        // B retires Y from inside its own finalizer Z, then waits until A is done.
        let z = table.alloc_resource_with_dtor((), move |_| {
            drop(y);
            y_retired.send(()).unwrap();
            z_may_return.recv_timeout(WAIT).expect("A finishes");
        });
        let b_id = std::thread::scope(|scope| {
            scope.spawn(move || {
                drop(x);
                a_done.send(()).unwrap();
            });
            scope
                .spawn(move || {
                    b_may_start.recv_timeout(WAIT).expect("A is in X");
                    drop(z);
                    std::thread::current().id()
                })
                .join()
                .expect("thread B")
        });
        assert_eq!(
            *ran_y_on.lock().unwrap(),
            Some(b_id),
            "only B runs B's entry"
        );
    }

    #[test]
    fn a_closed_table_entry_dropped_during_thread_exit_still_finalizes() {
        thread_local! {
            static KEPT: core::cell::RefCell<Option<ColdRef>> =
                const { core::cell::RefCell::new(None) };
        }

        let drops = Arc::new(AtomicUsize::new(0));
        let table = SharedColdResourceTable::new();
        table.close();
        let counted = |table: &SharedColdResourceTable| {
            let drops = Arc::clone(&drops);
            table.alloc_resource_with_dtor((), move |_| {
                drops.fetch_add(1, AtomicOrd::SeqCst);
            })
        };
        let kept = counted(&table);
        let other = counted(&table);
        std::thread::spawn(move || {
            // `KEPT` is set up first, so it is torn down after the batch the next
            // retirement sets up; dropping `kept` then finds no batch.
            KEPT.with(|slot| *slot.borrow_mut() = Some(kept));
            drop(other);
        })
        .join()
        .expect("thread exit finalizes without aborting");
        assert_eq!(drops.load(AtomicOrd::SeqCst), 2);
    }

    #[test]
    fn a_closed_table_runs_later_destructors_on_the_retiring_thread() {
        let drops = Arc::new(AtomicUsize::new(0));
        let table = SharedColdResourceTable::new();
        let counted = |drops: &Arc<AtomicUsize>| {
            let drops = Arc::clone(drops);
            table.alloc_resource_with_dtor((), move |_| {
                drops.fetch_add(1, AtomicOrd::SeqCst);
            })
        };
        let before = counted(&drops);
        let after = counted(&drops);
        drop(before);
        assert_eq!(drops.load(AtomicOrd::SeqCst), 0, "queued for a scheduler");
        assert_eq!(table.close().drained_resources, 1);
        assert_eq!(drops.load(AtomicOrd::SeqCst), 1);
        drop(after);
        assert_eq!(
            drops.load(AtomicOrd::SeqCst),
            2,
            "no scheduler drains a closed table"
        );
        assert_eq!(table.pending_count(), 0);
    }
}
