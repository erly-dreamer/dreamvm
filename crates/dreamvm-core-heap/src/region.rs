//! Generational per-actor `RegionOwner` (`Young`, `Old`, `Literal`), `OriginAlloc`-backed
//! slabs (`Vec<RawWord, OriginAlloc<Processes>>`), `bin_vheap` off-heap binary pressure
//! tracking, `std::mem::DropGuard` (`1.100.0`) transactional bump checkpoints, lifetime-branded
//! `TurnRead<'a, 'turn>`, and 4-phase Cheney copying Minor GC + `OverflowScratch` DAG promotion.

use core::hint::cold_path;
use core::marker::PhantomData;
use core::ops::Range;
use core::sync::atomic::{AtomicU64, Ordering};
use std::collections::{HashMap, HashSet};
use std::mem::DropGuard;
use std::sync::Arc;

use dreamvm_core_word::{
    BrandWord, FLATMAP_FLAG_ALL_ATOMS, FLATMAP_FLAG_SORTED_CANON, HDR_BIG_INT, HDR_CLOSURE,
    HDR_COLD_HANDLE, HDR_EXTERNAL_ID, HDR_FLATMAP, HDR_FLOAT, HDR_HAMT_NODE, HDR_HEAP_BIN,
    HDR_LOCAL_REF, HDR_MATCH_CTX, HDR_NATIVE_REC, HDR_REFC_BIN, HDR_SUB_BIN, HDR_SUBTAG_MASK,
    HDR_TUPLE, RawWord, SPACE_LITERAL, SPACE_OLD, SPACE_YOUNG, TAG_BOXED, TAG_CONS, TAG_FORWARD,
    TAG_HEADER, TAG_MASK, TAG_TUPLE,
};

use crate::cold_resources::{ColdCustodyTable, ColdRef, cold_handle_key};
use crate::etf_wire::RawWordSource;
use crate::literal_pool::{LiteralPool, LiteralSnapshot};
use crate::origin_alloc::{Binary, OriginAlloc, Processes};

const NO_FREE_BIN: u32 = u32::MAX;
/// Initial binary virtual heap limit in bytes (`46,422` words).
pub const DEFAULT_BIN_VHEAP_LIMIT: usize = 46_422 * core::mem::size_of::<RawWord>();

pub type ProcWordVec = Vec<RawWord, OriginAlloc<Processes>>;
pub type ProcDictVec = Vec<(RawWord, RawWord), OriginAlloc<Processes>>;
pub type ThinProcDict = Option<Box<ProcDictVec, OriginAlloc<Processes>>>;

/// Virtual-heap charge in bytes. Allocation charges newly added backing bytes.
/// Collections recount live refc wrappers by their visible extent.
#[inline(always)]
#[must_use]
pub const fn vheap_charge(byte_len: usize) -> usize {
    byte_len
}
pub type TrackedBinVec = Vec<u8, OriginAlloc<Binary>>;

enum TrackedBinStorage {
    /// Zero-copy `.rodata` slice from a build-time `PrevalidatedBootImage` (`0` `OriginAlloc<Binary>` bytes).
    Static(&'static [u8]),
    /// Shared immutable slice from a runtime-loaded snapshot image (`0` per-isolate copies).
    SharedSlice(Arc<[u8]>),
    /// Standard heap-allocated binary buffer accounted under `OriginAlloc<Binary>`.
    Owned(Box<[u8], OriginAlloc<Binary>>),
}

impl TrackedBinStorage {
    #[inline(always)]
    fn as_slice(&self) -> &[u8] {
        match self {
            Self::Static(s) => s,
            Self::SharedSlice(s) => s,
            Self::Owned(b) => b,
        }
    }
}

/// Sentinel for [`TrackedBinBox::utf8_valid`] indicating no span has been verified yet.
const UTF8_SPAN_UNVERIFIED: u64 = u64::MAX;

#[inline(always)]
const fn pack_utf8_span(start: u32, end: u32) -> u64 {
    ((start as u64) << 32) | (end as u64)
}

#[inline(always)]
const fn unpack_utf8_span(packed: u64) -> (usize, usize) {
    ((packed >> 32) as usize, (packed & 0xFFFF_FFFF) as usize)
}

/// Immutable off-heap binary bytes tracked under the `Binary` category (or borrowed zero-copy
/// from `.rodata` when rehydrated from a `PrevalidatedBootImage`).
///
/// A resource binary (`enif_make_resource_binary`) also holds custody of its
/// native resource, so the resource lives while any term refers to the bytes,
/// and the binary decodes back to that resource.
pub struct TrackedBinBox {
    bytes: TrackedBinStorage,
    resource: Option<ColdRef>,
    /// Lock-free packed `(start: u32, end: u32)` byte span known to be valid UTF-8,
    /// or [`UTF8_SPAN_UNVERIFIED`]. Enables zero-copy, zero-rescan UTF-8 skipping on
    /// repeated `re:grun/3` / `re:run` calls over the same immutable off-heap binary.
    utf8_valid: AtomicU64,
}

impl TrackedBinBox {
    /// Wraps a `'static` `.rodata` byte slice with zero heap allocation.
    #[inline]
    #[must_use]
    pub const fn from_static(bytes: &'static [u8]) -> Self {
        Self {
            bytes: TrackedBinStorage::Static(bytes),
            resource: None,
            utf8_valid: AtomicU64::new(UTF8_SPAN_UNVERIFIED),
        }
    }

    /// Wraps a shared immutable byte slice (`Arc<[u8]>`) from a loaded snapshot image.
    #[inline]
    #[must_use]
    pub fn from_shared_slice(bytes: Arc<[u8]>) -> Self {
        Self {
            bytes: TrackedBinStorage::SharedSlice(bytes),
            resource: None,
            utf8_valid: AtomicU64::new(UTF8_SPAN_UNVERIFIED),
        }
    }

    /// Whether this binary borrows `.rodata` or a shared snapshot slice rather than owning an `OriginAlloc<Binary>` box.
    #[inline]
    #[must_use]
    pub const fn is_snapshot_borrowed(&self) -> bool {
        matches!(
            self.bytes,
            TrackedBinStorage::Static(_) | TrackedBinStorage::SharedSlice(_)
        )
    }

    /// Bytes that belong to `resource`.
    #[must_use]
    pub fn with_resource(bytes: &[u8], resource: ColdRef) -> Self {
        Self {
            resource: Some(resource),
            ..alloc_tracked_bin_box(bytes)
        }
    }

    /// Fallibly allocates bytes that belong to `resource`, returning `None` on OOM.
    #[must_use]
    pub fn try_with_resource(bytes: &[u8], resource: ColdRef) -> Option<Self> {
        Some(Self {
            resource: Some(resource),
            ..try_alloc_tracked_bin_box(bytes)?
        })
    }

    /// The native resource these bytes belong to, if any.
    #[inline]
    #[must_use]
    pub fn resource(&self) -> Option<&ColdRef> {
        self.resource.as_ref()
    }

    /// Physical byte length charged to a heap's binary virtual heap.
    #[inline]
    #[must_use]
    pub fn vheap_bytes(&self) -> usize {
        self.bytes.as_slice().len()
    }

    /// Returns `true` if `range` lies inside an already-verified UTF-8 span of this
    /// immutable binary AND both `range.start` and `range.end` fall on UTF-8 character
    /// boundaries (`O(1)`, zero-copy, race-free).
    #[inline]
    #[must_use]
    pub fn has_verified_utf8(&self, range: &Range<usize>) -> bool {
        let bytes = self.bytes.as_slice();
        if range.start > range.end || range.end > bytes.len() {
            return false;
        }
        if range.start == range.end {
            return true;
        }
        let packed = self.utf8_valid.load(Ordering::Acquire);
        if packed == UTF8_SPAN_UNVERIFIED {
            return false;
        }
        let (from, end) = unpack_utf8_span(packed);
        if from > range.start || range.end > end {
            return false;
        }
        let start_ok = range.start == from || (bytes[range.start] & 0xC0) != 0x80;
        let end_ok = range.end == end || (bytes[range.end] & 0xC0) != 0x80;
        start_ok && end_ok
    }

    /// Atomically records that `self[range]` has been verified as valid UTF-8.
    ///
    /// Overlapping or adjacent verified spans are merged lock-free; disjoint spans keep
    /// the wider span. Spans above `u32::MAX` are silently ignored so `has_verified_utf8`
    /// simply falls back to normal validation.
    #[inline]
    pub fn mark_verified_utf8(&self, range: Range<usize>) {
        let len = self.bytes.as_slice().len();
        if range.start >= range.end || range.end > len {
            return;
        }
        let (Ok(start_u32), Ok(end_u32)) = (u32::try_from(range.start), u32::try_from(range.end))
        else {
            return;
        };
        let _ = self
            .utf8_valid
            .try_update(Ordering::AcqRel, Ordering::Acquire, |cur| {
                if cur == UTF8_SPAN_UNVERIFIED {
                    return Some(pack_utf8_span(start_u32, end_u32));
                }
                let (cur_start, cur_end) = unpack_utf8_span(cur);
                if cur_start <= range.start && range.end <= cur_end {
                    return None;
                }
                // Overlapping or adjacent valid UTF-8 spans form a valid UTF-8 union.
                if range.start <= cur_end && cur_start <= range.end {
                    let merged_start = cur_start.min(range.start) as u32;
                    let merged_end = cur_end.max(range.end) as u32;
                    return Some(pack_utf8_span(merged_start, merged_end));
                }
                if range.end - range.start > cur_end - cur_start {
                    Some(pack_utf8_span(start_u32, end_u32))
                } else {
                    None
                }
            });
    }

    /// A zero-filled owned buffer of `len` bytes, or `None` when the allocation fails.
    #[must_use]
    pub fn try_zeroed(len: usize) -> Option<Self> {
        let mut vec: TrackedBinVec = Vec::new_in(OriginAlloc::new());
        vec.try_reserve_exact(len).ok()?;
        vec.resize(len, 0);
        Some(vec.into())
    }

    /// The bytes of an owned buffer for writing, or `None` for a borrowed snapshot slice.
    #[must_use]
    pub fn owned_bytes_mut(&mut self) -> Option<&mut [u8]> {
        match &mut self.bytes {
            TrackedBinStorage::Owned(bytes) => Some(bytes),
            TrackedBinStorage::Static(_) | TrackedBinStorage::SharedSlice(_) => None,
        }
    }

    /// A copy of the first `len` bytes, belonging to the same resource.
    #[must_use]
    pub fn prefix(&self, len: usize) -> Option<Self> {
        Some(Self {
            resource: self.resource.clone(),
            ..alloc_tracked_bin_box(self.bytes.as_slice().get(..len)?)
        })
    }
}

impl From<TrackedBinVec> for TrackedBinBox {
    fn from(bytes: TrackedBinVec) -> Self {
        Self {
            bytes: TrackedBinStorage::Owned(bytes.into_boxed_slice()),
            resource: None,
            utf8_valid: AtomicU64::new(UTF8_SPAN_UNVERIFIED),
        }
    }
}

impl core::ops::Deref for TrackedBinBox {
    type Target = [u8];

    #[inline(always)]
    fn deref(&self) -> &[u8] {
        self.bytes.as_slice()
    }
}

impl AsRef<[u8]> for TrackedBinBox {
    #[inline(always)]
    fn as_ref(&self) -> &[u8] {
        self.bytes.as_slice()
    }
}

/// Allocates a [`TrackedBinBox`] copy of `bytes`.
pub fn alloc_tracked_bin_box(bytes: &[u8]) -> TrackedBinBox {
    let mut vec: TrackedBinVec = Vec::with_capacity_in(bytes.len(), OriginAlloc::new());
    vec.extend_from_slice(bytes);
    vec.into()
}

/// Fallibly allocates a [`TrackedBinBox`] copy of `bytes`, returning `None` on OOM.
#[must_use]
pub fn try_alloc_tracked_bin_box(bytes: &[u8]) -> Option<TrackedBinBox> {
    let mut vec: TrackedBinVec = Vec::new_in(OriginAlloc::new());
    vec.try_reserve_exact(bytes.len()).ok()?;
    vec.extend_from_slice(bytes);
    Some(vec.into())
}

/// Allocates a `Vec<u8, OriginAlloc<Binary>>` tracked under the `Binary` category.
pub fn alloc_tracked_bin_vec(bytes: &[u8], extra_cap: usize) -> TrackedBinVec {
    let mut vec: TrackedBinVec =
        Vec::with_capacity_in(bytes.len().saturating_add(extra_cap), OriginAlloc::new());
    vec.extend_from_slice(bytes);
    vec
}

/// Off-heap binary payload backing tracked by `OriginAlloc<Binary>`.
pub enum BinBacking {
    /// Immutable reference-counted bytes shared zero-copy across actors and slices.
    Shared(Arc<TrackedBinBox>),
    /// Uniquely owned growable buffer supporting amortized `O(1)` in-place `bs_append`.
    Writable(TrackedBinVec),
}

impl BinBacking {
    #[inline(always)]
    pub fn as_slice(&self) -> &[u8] {
        match self {
            Self::Shared(arc) => arc.as_ref().as_ref(),
            Self::Writable(vec) => vec.as_slice(),
        }
    }

    #[inline(always)]
    pub fn byte_capacity(&self) -> usize {
        match self {
            Self::Shared(arc) => arc.len(),
            Self::Writable(vec) => vec.capacity(),
        }
    }
}

/// A shared backing clones its `Arc`; a writable one copies its bytes into a new
/// buffer with the same spare capacity, so two writable clones never alias.
impl Clone for BinBacking {
    fn clone(&self) -> Self {
        match self {
            Self::Shared(arc) => Self::Shared(Arc::clone(arc)),
            Self::Writable(vec) => Self::Writable(alloc_tracked_bin_vec(
                vec.as_slice(),
                vec.capacity().saturating_sub(vec.len()),
            )),
        }
    }
}

/// One slot of an [`OffHeapBinTable`]. The table owns the free list: `next_free`
/// links empty slots from the table's private head, so code outside the table
/// reads these fields and leaves the free links alone.
pub struct BinSlot {
    pub backing: Option<BinBacking>,
    pub next_free: u32,
    pub in_old: bool,
    pub marked_young: bool,
}

/// Clones the backing (see [`BinBacking`]'s `Clone`), keeps the free link and
/// `Old` mark, and clears the young mark, which only a running collection sets.
impl Clone for BinSlot {
    fn clone(&self) -> Self {
        Self {
            backing: self.backing.clone(),
            next_free: self.next_free,
            in_old: self.in_old,
            marked_young: false,
        }
    }
}

/// Per-actor off-heap binary table (`MSO` / `ProcBin` equivalent with `O(1)` indexed access).
pub struct OffHeapBinTable {
    pub slots: Vec<BinSlot, OriginAlloc<Processes>>,
    free_head: u32,
}

/// Keeps the source's slot numbering and free list, so binary ids in a cloned
/// heap name the same slots. Writable slots copy their bytes.
impl Clone for OffHeapBinTable {
    fn clone(&self) -> Self {
        let mut slots = Vec::with_capacity_in(self.slots.len(), OriginAlloc::new());
        for s in &self.slots {
            slots.push(s.clone());
        }
        Self {
            slots,
            free_head: self.free_head,
        }
    }
}

impl OffHeapBinTable {
    /// Whether binary `id` is a growable buffer appends write into.
    pub fn is_writable(&self, id: u32) -> bool {
        self.slots
            .get(id as usize)
            .and_then(|slot| slot.backing.as_ref())
            .is_some_and(|backing| matches!(backing, BinBacking::Writable(_)))
    }

    pub fn new() -> Self {
        Self {
            slots: Vec::new_in(OriginAlloc::new()),
            free_head: NO_FREE_BIN,
        }
    }

    /// Makes the next allocated slot infallible: a free slot exists, or the table has room to
    /// push one. Returns `false` when the table cannot grow.
    #[must_use]
    pub fn try_reserve_slot(&mut self) -> bool {
        (self.free_head as usize) < self.slots.len() || self.slots.try_reserve(1).is_ok()
    }

    /// The bytes the slot table may add to the isolate's total when the next allocation
    /// must grow it: none while a free slot or spare capacity remains, otherwise a doubling
    /// of the table (at least four slots), the most `Vec` growth takes.
    #[must_use]
    pub fn growth_bytes(&self) -> usize {
        if (self.free_head as usize) < self.slots.len() || self.slots.len() < self.slots.capacity()
        {
            return 0;
        }
        self.slots
            .capacity()
            .max(4)
            .saturating_mul(size_of::<BinSlot>())
    }

    fn insert_backing(&mut self, backing: BinBacking) -> u32 {
        let free_idx = self.free_head;
        if let Some(slot) = self.slots.get_mut(free_idx as usize) {
            self.free_head = slot.next_free;
            slot.backing = Some(backing);
            // Leave `slot.next_free` intact so `rewind_to` can walk the exact
            // popped chain from `mark_free_head` to `self.free_head` in O(reused)
            // without an intervening GC or extra per-slot metadata.
            slot.in_old = false;
            slot.marked_young = false;
            free_idx
        } else {
            let idx = self.slots.len() as u32;
            // `NO_FREE_BIN` is the free-list sentinel, never a slot id.
            debug_assert!(idx != NO_FREE_BIN, "off-heap binary table is full");
            self.slots.push(BinSlot {
                backing: Some(backing),
                next_free: NO_FREE_BIN,
                in_old: false,
                marked_young: false,
            });
            idx
        }
    }

    pub(crate) fn rewind_mark(&self) -> (u32, usize) {
        (self.free_head, self.slots.len())
    }

    /// Drops every slot allocated since `rewind_mark` in `O(reused)` time.
    ///
    /// Invariant: caller (`RegionOwner::rewind_young`) must ensure no collection or
    /// sweep has run since `rewind_mark` was captured, so `mark_free_head` leads through
    /// the exact chain of reused slots up to `self.free_head` and all slots at
    /// `mark_len..` were newly pushed. `HeapMut::rewind` is the second caller and
    /// holds the same no-intervening-collection invariant.
    pub(crate) fn rewind_to(&mut self, (mark_free_head, mark_len): (u32, usize)) {
        let mut cur = mark_free_head;
        while cur != self.free_head {
            let Some(slot) = self.slots.get_mut(cur as usize) else {
                debug_assert!(false, "rewind_to encountered out-of-bounds free-list index");
                break;
            };
            slot.backing = None;
            slot.in_old = false;
            slot.marked_young = false;
            cur = slot.next_free;
        }
        self.free_head = mark_free_head;
        self.slots.truncate(mark_len);
    }

    pub fn alloc_shared_bytes(&mut self, bytes: &[u8]) -> u32 {
        self.insert_backing(BinBacking::Shared(Arc::new(alloc_tracked_bin_box(bytes))))
    }

    pub fn alloc_shared_arc(&mut self, arc: Arc<TrackedBinBox>) -> u32 {
        self.insert_backing(BinBacking::Shared(arc))
    }

    /// A writable binary whose writers have claimed its current bytes.
    pub fn alloc_writable(&mut self, bytes: TrackedBinVec) -> u32 {
        self.insert_backing(BinBacking::Writable(bytes))
    }

    #[inline(always)]
    pub fn get_slice(&self, id: u32, byte_len: usize) -> Option<&[u8]> {
        let backing = self.slots.get(id as usize)?.backing.as_ref()?;
        backing.as_slice().get(..byte_len)
    }

    /// The bytes [`Self::freeze_to_shared`] copies for `id` at `byte_len`: none
    /// when the slot already holds a shared buffer of exactly that length.
    #[must_use]
    pub fn freeze_copy_bytes(&self, id: u32, byte_len: usize) -> usize {
        match self.slots.get(id as usize).and_then(|s| s.backing.as_ref()) {
            Some(BinBacking::Shared(arc)) if arc.len() == byte_len => 0,
            _ => byte_len,
        }
    }

    /// Shared bytes for the first `byte_len` bytes of binary `id`, for a value
    /// leaving the heap. A shared slot of exactly that length clones its `Arc`; a
    /// shorter shared view copies the prefix into a new buffer that keeps the same
    /// native resource. A writable slot copies its bytes; when the copy covers the
    /// whole buffer, the slot itself becomes that shared buffer, while a prefix
    /// leaves the slot writable.
    pub fn freeze_to_shared(&mut self, id: u32, byte_len: usize) -> Option<Arc<TrackedBinBox>> {
        let slot = self.slots.get_mut(id as usize)?;
        match slot.backing.as_ref()? {
            BinBacking::Shared(arc) => {
                if byte_len == arc.len() {
                    Some(Arc::clone(arc))
                } else {
                    Some(Arc::new(arc.prefix(byte_len)?))
                }
            }
            BinBacking::Writable(vec) => {
                let prefix = vec.get(..byte_len)?;
                let shared = Arc::new(alloc_tracked_bin_box(prefix));
                if byte_len == vec.len() {
                    slot.backing = Some(BinBacking::Shared(Arc::clone(&shared)));
                }
                Some(shared)
            }
        }
    }

    pub fn active_count(&self) -> usize {
        self.slots.iter().filter(|s| s.backing.is_some()).count()
    }

    /// Exports every slot's backing (`Some(Arc<TrackedBinBox>)` or `None`) for
    /// build-time snapshot capture while preserving exact `id: u32` slot indices.
    /// Each writable slot is frozen in place to the exported shared buffer.
    pub fn export_snapshot_slots(&mut self) -> Vec<Option<Arc<TrackedBinBox>>> {
        let len = self.slots.len();
        let mut out = Vec::with_capacity(len);
        for idx in 0..len {
            let byte_len = self.slots[idx]
                .backing
                .as_ref()
                .map_or(0, |b| b.as_slice().len());
            if self.slots[idx].backing.is_some() {
                out.push(self.freeze_to_shared(idx as u32, byte_len));
            } else {
                out.push(None);
            }
        }
        out
    }

    /// Reconstructs an [`OffHeapBinTable`] from snapshot slots, marking live entries `in_old = true`.
    #[must_use]
    pub fn from_snapshot_slots(slots_in: Vec<Option<Arc<TrackedBinBox>>>) -> Self {
        let mut slots: Vec<BinSlot, OriginAlloc<Processes>> =
            Vec::with_capacity_in(slots_in.len(), OriginAlloc::new());
        let mut free_head = NO_FREE_BIN;
        for (idx, opt) in slots_in.into_iter().enumerate() {
            match opt {
                Some(arc) => slots.push(BinSlot {
                    backing: Some(BinBacking::Shared(arc)),
                    next_free: NO_FREE_BIN,
                    in_old: true,
                    marked_young: false,
                }),
                None => {
                    let prev_head = free_head;
                    free_head = idx as u32;
                    slots.push(BinSlot {
                        backing: None,
                        next_free: prev_head,
                        in_old: false,
                        marked_young: false,
                    });
                }
            }
        }
        Self { slots, free_head }
    }

    /// Returns `(bin_ident, byte_size, refc_count)` for every live off-heap binary slot,
    /// matching `erlang:process_info(Pid, binary)`'s `{binary, [{Id, Size, Refc}, ...]}`.
    pub fn live_binary_infos(&self) -> Vec<(u64, usize, usize)> {
        let mut out = Vec::new();
        for (idx, slot) in self.slots.iter().enumerate() {
            if let Some(backing) = &slot.backing {
                match backing {
                    BinBacking::Shared(arc) => {
                        let ptr_id = arc.as_ptr() as usize as u64;
                        out.push((ptr_id, arc.len(), Arc::strong_count(arc)));
                    }
                    BinBacking::Writable(vec) => {
                        let ptr_id = (vec.as_ptr() as usize as u64) ^ ((idx as u64) << 48);
                        out.push((ptr_id, vec.len(), 1));
                    }
                }
            }
        }
        out
    }

    pub(crate) fn reset_all_marks_for_full_gc(&mut self) {
        for slot in &mut self.slots {
            slot.in_old = false;
            slot.marked_young = false;
        }
    }

    pub(crate) fn begin_minor_gc(&mut self) {
        for slot in &mut self.slots {
            slot.marked_young = false;
        }
    }

    /// Marks binary `id` as reachable in `Young` and returns `byte_len`, the
    /// wrapper's length, which the collector charges whether or not `id` names a
    /// live slot.
    #[inline(always)]
    pub(crate) fn mark_young(&mut self, id: u32, byte_len: usize) -> usize {
        if let Some(slot) = self.slots.get_mut(id as usize) {
            slot.marked_young = true;
        }
        byte_len
    }

    /// Keeps binary `id` alive in `Old`. Pressure is charged per wrapper by the owner.
    #[inline(always)]
    pub(crate) fn mark_promoted_old(&mut self, id: u32) {
        if let Some(slot) = self.slots.get_mut(id as usize) {
            slot.in_old = true;
        }
    }

    /// The allocation size binary `id` reports to `binary:referenced_byte_size/1`:
    /// the backing's size, never less than `byte_len`. An `id` without a backing
    /// reports `byte_len` rather than failing, since this only answers a size query.
    pub fn referenced_bytes(&self, id: u32, byte_len: usize) -> usize {
        match self.slots.get(id as usize).and_then(|s| s.backing.as_ref()) {
            Some(BinBacking::Shared(shared)) => shared.len().max(byte_len),
            Some(BinBacking::Writable(vec)) => vec.capacity().max(byte_len),
            None => byte_len,
        }
    }

    /// The bytes binary `id` charges to a virtual binary heap.
    #[inline]
    pub fn charged_bytes(&self, _id: u32, byte_len: usize) -> usize {
        byte_len
    }

    pub(crate) fn sweep_unmarked_young(&mut self) -> usize {
        let mut swept = 0;
        for (idx, slot) in self.slots.iter_mut().enumerate() {
            if slot.backing.is_some() && !slot.in_old && !slot.marked_young {
                slot.backing = None;
                slot.next_free = self.free_head;
                self.free_head = idx as u32;
                swept += 1;
            }
        }
        swept
    }
}

impl Default for OffHeapBinTable {
    fn default() -> Self {
        Self::new()
    }
}

/// Words in a heap scope's first overflow buffer.
const FIRST_OVERFLOW_WORDS: usize = 64;

/// Cold spill arena created lazily only if `Young` fills mid-BIF before a safe GC point.
///
/// The builders write the words they are given: callers pass headers, slot ids
/// and element words that are valid for the enclosing heap (for example, a
/// `bin_id` from that heap's [`OffHeapBinTable`]), as the heap's own builders do.
pub struct OverflowScratch {
    pub words: ProcWordVec,
}

impl OverflowScratch {
    pub fn with_capacity(cap: usize) -> Self {
        cold_path();
        Self {
            words: Vec::with_capacity_in(cap, OriginAlloc::new()),
        }
    }

    #[inline(never)]
    #[cold]
    pub fn alloc_cons(&mut self, head: RawWord, tail: RawWord) -> RawWord {
        cold_path();
        let idx = self.words.len();
        self.words.push(head);
        self.words.push(tail);
        RawWord::overflow_ref(TAG_CONS, idx)
    }

    #[inline(never)]
    #[cold]
    pub fn alloc_byte_list_with_tail(&mut self, bytes: &[u8], tail: RawWord) -> RawWord {
        self.alloc_list(bytes.iter().map(|&b| RawWord::small(i64::from(b))), tail)
    }

    #[inline(never)]
    #[cold]
    pub fn alloc_word_list(&mut self, elems: &[RawWord]) -> RawWord {
        self.alloc_list(elems.iter().copied(), RawWord::NIL)
    }

    /// A list of `elems` ending in `tail`, as consecutive cons cells; `tail` itself
    /// when `elems` is empty.
    fn alloc_list(
        &mut self,
        elems: impl ExactSizeIterator<Item = RawWord>,
        tail: RawWord,
    ) -> RawWord {
        cold_path();
        let n = elems.len();
        if n == 0 {
            return tail;
        }
        let base = self.words.len();
        self.words.reserve(2 * n);
        for (i, head) in elems.enumerate() {
            let next = if i + 1 < n {
                RawWord::overflow_ref(TAG_CONS, base + 2 * (i + 1))
            } else {
                tail
            };
            self.words.push(head);
            self.words.push(next);
        }
        RawWord::overflow_ref(TAG_CONS, base)
    }

    #[inline(never)]
    #[cold]
    pub fn alloc_tuple2(&mut self, a: RawWord, b: RawWord) -> RawWord {
        cold_path();
        let idx = self.words.len();
        self.words.push(RawWord::tuple_header(2));
        self.words.push(a);
        self.words.push(b);
        RawWord::overflow_ref(TAG_TUPLE, idx)
    }

    /// Boxes `elems` as a tuple in this scratch. The arity is not checked: the caller
    /// must keep it within OTP's `MAX_ARITYVAL`, `(1 << 24) - 1`, as guest-facing
    /// builders do (`dreamvm_core_bif::term_ops::MAX_TUPLE_ARITY`).
    #[inline(never)]
    #[cold]
    pub fn alloc_tuple(&mut self, elems: &[RawWord]) -> RawWord {
        if elems.is_empty() {
            return RawWord::EMPTY_TUPLE;
        }
        cold_path();
        let idx = self.words.len();
        self.words.push(RawWord::tuple_header(elems.len()));
        self.words.extend_from_slice(elems);
        RawWord::overflow_ref(TAG_TUPLE, idx)
    }

    #[inline(never)]
    #[cold]
    pub fn alloc_flatmap(&mut self, flags: u8, keys_word: RawWord, vals: &[RawWord]) -> RawWord {
        cold_path();
        let idx = self.words.len();
        self.words.push(RawWord::flatmap_header(vals.len(), flags));
        self.words.push(keys_word);
        self.words.extend_from_slice(vals);
        RawWord::overflow_ref(TAG_BOXED, idx)
    }

    #[inline(never)]
    #[cold]
    pub fn alloc_heap_bin(&mut self, bytes: &[u8]) -> RawWord {
        cold_path();
        let idx = self.words.len();
        self.words.push(RawWord::heap_bin_header(bytes.len()));
        pack_bytes_le_into_proc_vec(&mut self.words, bytes);
        RawWord::overflow_ref(TAG_BOXED, idx)
    }

    #[inline(never)]
    #[cold]
    pub fn alloc_refc_bin(&mut self, byte_len: usize, bin_id: u32) -> RawWord {
        cold_path();
        let idx = self.words.len();
        self.words.push(RawWord::refc_bin_header(byte_len));
        self.words.push(RawWord(bin_id as u64));
        RawWord::overflow_ref(TAG_BOXED, idx)
    }

    #[inline(never)]
    #[cold]
    pub fn alloc_sub_bin(
        &mut self,
        bit_len_rem: u8,
        bit_off_rem: u8,
        orig_bin: RawWord,
        byte_offset: usize,
        byte_len: usize,
    ) -> RawWord {
        cold_path();
        let idx = self.words.len();
        self.words
            .push(RawWord::sub_bin_header(bit_len_rem, bit_off_rem));
        self.words.push(orig_bin);
        self.words.push(RawWord(byte_offset as u64));
        self.words.push(RawWord(byte_len as u64));
        RawWord::overflow_ref(TAG_BOXED, idx)
    }

    #[inline(never)]
    #[cold]
    pub fn alloc_float(&mut self, val: f64) -> RawWord {
        cold_path();
        let idx = self.words.len();
        self.words.push(RawWord::float_header());
        self.words.push(RawWord(val.to_bits()));
        RawWord::overflow_ref(TAG_BOXED, idx)
    }

    #[inline(never)]
    #[cold]
    pub fn alloc_big_int(&mut self, is_negative: bool, limbs: &[u64]) -> RawWord {
        cold_path();
        let idx = self.words.len();
        self.words
            .push(RawWord::big_int_header(is_negative, limbs.len()));
        for &limb in limbs {
            self.words.push(RawWord(limb));
        }
        RawWord::overflow_ref(TAG_BOXED, idx)
    }

    #[inline(never)]
    #[cold]
    pub fn alloc_hamt_node(&mut self, hdr: RawWord, words: &[RawWord]) -> RawWord {
        cold_path();
        let idx = self.words.len();
        self.words.push(hdr);
        self.words.extend_from_slice(words);
        RawWord::overflow_ref(TAG_BOXED, idx)
    }

    #[inline(never)]
    #[cold]
    pub fn alloc_match_ctx(
        &mut self,
        orig_bin: RawWord,
        bit_offset: u64,
        bit_limit: u64,
    ) -> RawWord {
        cold_path();
        let idx = self.words.len();
        self.words.push(RawWord::match_ctx_header());
        self.words.push(orig_bin);
        self.words.push(RawWord(bit_offset));
        self.words.push(RawWord(bit_limit));
        RawWord::overflow_ref(TAG_BOXED, idx)
    }

    #[inline(never)]
    #[cold]
    pub fn alloc_closure(
        &mut self,
        flags: u8,
        target_packed: u64,
        env_words: &[RawWord],
    ) -> RawWord {
        cold_path();
        let idx = self.words.len();
        self.words
            .push(RawWord::closure_header(env_words.len(), flags));
        self.words.push(RawWord(target_packed));
        self.words.extend_from_slice(env_words);
        RawWord::overflow_ref(TAG_BOXED, idx)
    }

    #[inline(never)]
    #[cold]
    pub fn alloc_local_ref(&mut self, ref_id: u64) -> RawWord {
        cold_path();
        let idx = self.words.len();
        self.words.push(RawWord::local_ref_header());
        self.words.push(RawWord(ref_id));
        RawWord::overflow_ref(TAG_BOXED, idx)
    }
}

/// Packs `bytes` into `RawWord` slots, eight bytes per word in little-endian
/// order, zero-padding the last word.
///
/// `dst` must hold at least `bytes.len().div_ceil(8)` words; bytes past its end
/// are not written. The vector wrappers below reserve exactly that extent.
#[inline(always)]
pub fn pack_bytes_le_into_slice(dst: &mut [RawWord], bytes: &[u8]) {
    debug_assert!(dst.len() >= bytes.len().div_ceil(8));
    let (chunks, rem) = bytes.as_chunks::<8>();
    for (slot, chunk) in dst.iter_mut().zip(chunks.iter()) {
        *slot = RawWord(u64::from_le_bytes(*chunk));
    }
    if !rem.is_empty() {
        let mut arr = [0u8; 8];
        arr[..rem.len()].copy_from_slice(rem);
        if let Some(tail_slot) = dst.get_mut(chunks.len()) {
            *tail_slot = RawWord(u64::from_le_bytes(arr));
        }
    }
}

pub fn pack_bytes_le_into_proc_vec(dst: &mut ProcWordVec, bytes: &[u8]) {
    let data_words = bytes.len().div_ceil(8);
    let base = dst.len();
    dst.resize(base + data_words, RawWord(0));
    pack_bytes_le_into_slice(&mut dst[base..base + data_words], bytes);
}

pub fn pack_bytes_le_into_std_vec(dst: &mut Vec<RawWord>, bytes: &[u8]) {
    let data_words = bytes.len().div_ceil(8);
    let base = dst.len();
    dst.resize(base + data_words, RawWord(0));
    pack_bytes_le_into_slice(&mut dst[base..base + data_words], bytes);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HeaderLayout {
    pub total_words: usize,
    pub traced_start: usize,
    pub traced_end: usize,
    pub marks_refc_bin: bool,
}

/// The span of the object a header word starts, computed from the header alone:
/// its total words and the traced word range. `None` for a header kind with no
/// fixed layout. The caller has already admitted the object; this does not check
/// that the span fits the space or that its words are well formed.
#[inline(always)]
pub fn decode_header_layout(hdr: u64) -> Option<HeaderLayout> {
    let payload = RawWord::header_payload(hdr);
    match hdr & HDR_SUBTAG_MASK {
        HDR_TUPLE => Some(HeaderLayout {
            total_words: 1 + payload,
            traced_start: 1,
            traced_end: 1 + payload,
            marks_refc_bin: false,
        }),
        HDR_FLATMAP => Some(HeaderLayout {
            total_words: 2 + payload,
            traced_start: 1,
            traced_end: 2 + payload,
            marks_refc_bin: false,
        }),
        HDR_HEAP_BIN => {
            let data_words = payload.div_ceil(8);
            Some(HeaderLayout {
                total_words: 1 + data_words,
                traced_start: 0,
                traced_end: 0,
                marks_refc_bin: false,
            })
        }
        HDR_REFC_BIN => Some(HeaderLayout {
            total_words: 2,
            traced_start: 0,
            traced_end: 0,
            marks_refc_bin: true,
        }),
        HDR_SUB_BIN | HDR_MATCH_CTX => Some(HeaderLayout {
            total_words: 4,
            traced_start: 1,
            traced_end: 2,
            marks_refc_bin: false,
        }),
        // A head's size word is a small integer, so tracing it is a no-op.
        HDR_HAMT_NODE => {
            let total = RawWord::hamt_node_words(hdr);
            Some(HeaderLayout {
                total_words: total,
                traced_start: 1,
                traced_end: total,
                marks_refc_bin: false,
            })
        }
        HDR_CLOSURE => Some(HeaderLayout {
            total_words: 2 + payload,
            traced_start: 2,
            traced_end: 2 + payload,
            marks_refc_bin: false,
        }),
        HDR_NATIVE_REC => Some(HeaderLayout {
            total_words: 3 + payload,
            traced_start: 2,
            traced_end: 3 + payload,
            marks_refc_bin: false,
        }),
        HDR_FLOAT | HDR_LOCAL_REF | HDR_COLD_HANDLE => Some(HeaderLayout {
            total_words: 2,
            traced_start: 0,
            traced_end: 0,
            marks_refc_bin: false,
        }),
        HDR_EXTERNAL_ID => Some(HeaderLayout {
            total_words: dreamvm_core_word::erly_bridge::external_id_words(hdr),
            traced_start: 0,
            traced_end: 0,
            marks_refc_bin: false,
        }),
        HDR_BIG_INT => Some(HeaderLayout {
            total_words: 1 + payload,
            traced_start: 0,
            traced_end: 0,
            marks_refc_bin: false,
        }),
        _ => None,
    }
}

/// Computes a `FlatMap` header's flags (`ALL_ATOMS`, `SORTED_CANON`) from its keys
/// tuple's elements using Rust `1.94` `[T]::array_windows::<2>()`.
#[inline]
pub fn compute_flatmap_flags(keys: &[RawWord]) -> u8 {
    let all_atoms = keys.iter().all(|k| k.is_atom());
    let sorted = keys
        .array_windows::<2>()
        .all(|[a, b]| a.immediate_key_cmp(*b).is_lt());
    let mut flags = 0u8;
    if all_atoms {
        flags |= FLATMAP_FLAG_ALL_ATOMS;
    }
    if sorted {
        flags |= FLATMAP_FLAG_SORTED_CANON;
    }
    flags
}

/// Statistics returned by `RegionOwner::collect_minor`.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct MinorGcStats {
    /// Minor GC: words copied into the fresh young semi-space. Full GC: total words
    /// evacuated into the compacted young destination, which also includes the
    /// existing `SPACE_OLD` words Full relocates.
    pub copied_young_words: usize,
    pub promoted_old_words: usize,
    pub materialized_overflow_words: usize,
    pub swept_offheap_bins: usize,
    pub swept_cold_handles: usize,
    pub surviving_bin_vheap_young: usize,
}

/// Read view over one owner's `[Young, Old, Literal, Detached]` spaces and its
/// off-heap binary table, branded with the turn lifetime `'turn`. A view of a live
/// [`HeapMut`] scope can also cover that scope's spilled terms
/// ([`Self::with_overflow`]).
///
/// The space index is masked to `0..4`, so [`Self::space_slice`] needs no bounds
/// check. Readers check tags, headers and ranges before reading an object, but
/// the view cannot tell where objects start or which owner a word came from:
/// [`Self::new`] callers pass the spaces and binary table of a single owner (as
/// `RegionOwner::with_turn_read` does), and [`Self::brand`] callers pass a word
/// read from that same owner.
#[derive(Clone, Copy)]
#[repr(C)]
pub struct TurnRead<'a, 'turn> {
    spaces: [&'a [RawWord]; 4],
    bins: &'a OffHeapBinTable,
    overflow: Option<&'a [RawWord]>,
    _brand: PhantomData<fn(&'turn ()) -> &'turn ()>,
}

/// [`TurnRead::objects`]: a [`RawWordSource`] that also resolves overflow references.
#[derive(Clone, Copy)]
pub struct TurnObjects<'s, 'a, 'turn>(&'s TurnRead<'a, 'turn>);

impl RawWordSource for TurnObjects<'_, '_, '_> {
    #[inline]
    fn read_tail(&self, word: RawWord, expected_tag: u64) -> Option<&[RawWord]> {
        self.0.object_slice(word, expected_tag)
    }

    #[inline]
    fn read_bin_slice(&self, bin_id: u32, byte_len: usize) -> Option<&[u8]> {
        self.0.bins.get_slice(bin_id, byte_len)
    }
}

impl<'a, 'turn> TurnRead<'a, 'turn> {
    #[inline(always)]
    pub const fn new(spaces: [&'a [RawWord]; 4], bins: &'a OffHeapBinTable) -> Self {
        Self {
            spaces,
            bins,
            overflow: None,
            _brand: PhantomData,
        }
    }

    /// Adds the overflow words of the scope this view reads, so terms spilled there
    /// resolve too.
    ///
    /// [`Self::object_slice`], the accessors below, and the binary, bigint, flatmap and
    /// [`hamt_get`](crate::hamt::hamt_get) readers follow overflow references. Generic
    /// walks and comparisons do through [`Self::objects`]; given the `TurnRead` itself
    /// they see only the direct spaces.
    #[inline(always)]
    #[must_use]
    pub const fn with_overflow(mut self, overflow: Option<&'a [RawWord]>) -> Self {
        self.overflow = overflow;
        self
    }

    /// This view as a [`RawWordSource`] that also resolves overflow references.
    #[inline(always)]
    #[must_use]
    pub const fn objects(&self) -> TurnObjects<'_, 'a, 'turn> {
        TurnObjects(self)
    }

    /// The words from the object `raw` points at to the end of its space, when `raw` is
    /// a direct or overflow pointer tagged `expected_ptr_tag`.
    #[inline(always)]
    pub fn object_slice(&self, raw: RawWord, expected_ptr_tag: u64) -> Option<&'a [RawWord]> {
        let tag = raw.0 & TAG_MASK;
        if tag == expected_ptr_tag {
            self.space_slice(raw.0).get((raw.0 >> 5) as usize..)
        } else if tag == dreamvm_core_word::TAG_OVERFLOW {
            self.overflow_object(raw, expected_ptr_tag)
        } else {
            None
        }
    }

    #[cold]
    #[inline(never)]
    fn overflow_object(&self, raw: RawWord, expected_ptr_tag: u64) -> Option<&'a [RawWord]> {
        let (tag, idx) = raw.as_overflow_ref()?;
        if tag != expected_ptr_tag {
            return None;
        }
        self.overflow?.get(idx..)
    }

    /// The `[head, tail]` words of the list cell `raw`.
    #[inline(always)]
    pub fn cons_pair(&self, raw: RawWord) -> Option<[RawWord; 2]> {
        self.object_slice(raw, TAG_CONS)?
            .first_chunk::<2>()
            .copied()
    }

    #[inline(always)]
    pub const fn spaces(&self) -> &[&'a [RawWord]; 4] {
        &self.spaces
    }

    #[inline(always)]
    pub const fn bins(&self) -> &'a OffHeapBinTable {
        self.bins
    }

    #[inline(always)]
    pub fn space_slice(&self, word: u64) -> &'a [RawWord] {
        self.spaces[((word >> 3) as usize) & 0b11]
    }

    #[inline(always)]
    pub fn brand(&self, raw: RawWord) -> BrandWord<'turn> {
        BrandWord::from_raw_unchecked_brand(raw)
    }

    #[inline(always)]
    pub fn as_cons(&self, word: BrandWord<'turn>) -> Option<(BrandWord<'turn>, BrandWord<'turn>)> {
        let [head, tail] = self.cons_pair(word.raw())?;
        Some((
            BrandWord::from_raw_unchecked_brand(head),
            BrandWord::from_raw_unchecked_brand(tail),
        ))
    }

    #[inline(always)]
    pub fn tuple_element_1based(
        &self,
        word: BrandWord<'turn>,
        index_1based: usize,
    ) -> Option<BrandWord<'turn>> {
        if index_1based == 0 {
            return None;
        }
        let tail = self.object_slice(word.raw(), TAG_TUPLE)?;
        let hdr = tail.first()?.0;
        if (hdr & HDR_SUBTAG_MASK) != HDR_TUPLE {
            return None;
        }
        let arity = RawWord::header_payload(hdr);
        if index_1based > arity {
            return None;
        }
        let elem = *tail.get(index_1based)?;
        Some(BrandWord::from_raw_unchecked_brand(elem))
    }

    /// The arity of the tuple `word`, `Some(0)` for the immediate empty tuple, or
    /// `None` for any other term.
    #[inline(always)]
    pub fn tuple_arity(&self, word: BrandWord<'turn>) -> Option<usize> {
        if word.raw() == RawWord::EMPTY_TUPLE {
            return Some(0);
        }
        let hdr = self.object_slice(word.raw(), TAG_TUPLE)?.first()?.0;
        if (hdr & HDR_SUBTAG_MASK) != HDR_TUPLE {
            return None;
        }
        Some(RawWord::header_payload(hdr))
    }

    #[inline(always)]
    pub fn as_float(&self, word: BrandWord<'turn>) -> Option<f64> {
        let [hdr, bits] = *self
            .object_slice(word.raw(), TAG_BOXED)?
            .first_chunk::<2>()?;
        ((hdr.0 & HDR_SUBTAG_MASK) == HDR_FLOAT).then(|| f64::from_bits(bits.0))
    }
}

/// Typed runtime error codes shared across heap data engines and BIF wrappers.
#[repr(u8)]
#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
pub enum HeapErr {
    BadArg = 1,
    BadArity = 2,
    BadMap = 3,
    BadKey = 4,
    SystemLimit = 5,
}

/// Quota-preserving backing storage for an actor's `SPACE_OLD` (`0b01`) generation.
///
/// Snapshot-restored resident actors start with [`OldSpace::StaticBorrowed`] (directly over
/// `64 B`-aligned `.rodata` words) or [`OldSpace::SharedSlice`] (shared zero-copy across
/// runtime-loaded isolates), paying **`0` `OriginAlloc<Processes>` bytes** while read-only.
/// Unlike `std::borrow::Cow`, promotion to [`OldSpace::Owned`] allocates strictly inside
/// `OriginAlloc<Processes>` so per-isolate and VM-wide process memory accounting cannot be
/// bypassed, and `OldSpace` intentionally omits `DerefMut` so `.rodata` can never be written.
pub enum OldSpace {
    /// Immutable `'static` `.rodata` slice from a compiled `PrevalidatedBootImage`.
    StaticBorrowed(&'static [RawWord]),
    /// Immutable reference-counted slice shared zero-copy across isolates from an in-memory snapshot.
    SharedSlice(Arc<[RawWord]>),
    /// Mutable per-actor heap vector accounted under `OriginAlloc<Processes>`.
    Owned(ProcWordVec),
}

impl OldSpace {
    #[inline]
    #[must_use]
    pub const fn from_static(words: &'static [RawWord]) -> Self {
        Self::StaticBorrowed(words)
    }

    #[inline]
    #[must_use]
    pub fn from_shared(words: Arc<[RawWord]>) -> Self {
        Self::SharedSlice(words)
    }

    #[inline]
    #[must_use]
    pub fn with_capacity(words: usize) -> Self {
        Self::Owned(alloc_zeroed_proc_vec(words))
    }

    #[inline(always)]
    #[must_use]
    pub const fn is_borrowed(&self) -> bool {
        matches!(self, Self::StaticBorrowed(_) | Self::SharedSlice(_))
    }

    #[inline(always)]
    #[must_use]
    pub const fn is_static_borrowed(&self) -> bool {
        matches!(self, Self::StaticBorrowed(_))
    }

    #[inline(always)]
    #[must_use]
    pub fn as_slice(&self) -> &[RawWord] {
        match self {
            Self::StaticBorrowed(s) => s,
            Self::SharedSlice(s) => s,
            Self::Owned(v) => v.as_slice(),
        }
    }

    /// Physical allocated `OriginAlloc<Processes>` capacity (`0` while borrowed from `.rodata` / snapshot).
    #[inline(always)]
    #[must_use]
    pub fn owned_capacity(&self) -> usize {
        match self {
            Self::StaticBorrowed(_) | Self::SharedSlice(_) => 0,
            Self::Owned(v) => v.capacity(),
        }
    }

    /// Promotes `StaticBorrowed` or `SharedSlice` into an `OriginAlloc<Processes>` `ProcWordVec`
    /// copying `0..old_top`, and returns `&mut ProcWordVec`.
    #[inline]
    pub fn make_owned_mut(&mut self, old_top: usize) -> &mut ProcWordVec {
        if !matches!(self, Self::Owned(_)) {
            cold_path();
            let src = self.as_slice();
            let copy_len = old_top.min(src.len());
            let mut vec: ProcWordVec = Vec::with_capacity_in(copy_len, OriginAlloc::new());
            vec.extend_from_slice(&src[..copy_len]);
            *self = Self::Owned(vec);
        }
        match self {
            Self::Owned(vec) => vec,
            Self::StaticBorrowed(_) | Self::SharedSlice(_) => unreachable!(),
        }
    }

    /// Promotes to `Owned(ProcWordVec)` (if borrowed) and ensures `len() >= new_len` (zero-filled).
    pub fn promote_and_resize(&mut self, old_top: usize, new_len: usize) {
        let target = new_len.max(old_top);
        match self {
            Self::Owned(vec) => {
                if vec.len() < target {
                    vec.resize(target, RawWord(0));
                }
            }
            Self::StaticBorrowed(_) | Self::SharedSlice(_) => {
                cold_path();
                let src = self.as_slice();
                let copy_len = old_top.min(src.len());
                let mut vec: ProcWordVec = Vec::with_capacity_in(target, OriginAlloc::new());
                vec.extend_from_slice(&src[..copy_len]);
                vec.resize(target, RawWord(0));
                *self = Self::Owned(vec);
            }
        }
    }

    /// Updates word `idx` inside `0..old_top`, promoting a borrowed snapshot slice to
    /// `Owned(ProcWordVec)` in `OriginAlloc<Processes>` on demand.
    #[inline]
    pub fn write_word(&mut self, old_top: usize, idx: usize, word: RawWord) -> bool {
        if idx >= old_top {
            return false;
        }
        let vec = self.make_owned_mut(old_top);
        let Some(slot) = vec.get_mut(idx) else {
            return false;
        };
        *slot = word;
        true
    }

    /// Clears `old` after a Full GC evacuated all live objects into `young`.
    pub fn reset_after_full_gc(&mut self, shrink_to_live: bool) {
        match self {
            Self::StaticBorrowed(_) | Self::SharedSlice(_) => {
                *self = Self::Owned(Vec::new_in(OriginAlloc::new()));
            }
            Self::Owned(vec) => {
                vec.clear();
                if shrink_to_live || vec.capacity() > 4096 {
                    vec.shrink_to_fit();
                }
            }
        }
    }
}

impl core::ops::Deref for OldSpace {
    type Target = [RawWord];

    #[inline(always)]
    fn deref(&self) -> &[RawWord] {
        self.as_slice()
    }
}

impl AsRef<[RawWord]> for OldSpace {
    #[inline(always)]
    fn as_ref(&self) -> &[RawWord] {
        self.as_slice()
    }
}

/// Checks that `words`, the live `0..old_top` span of a compacted `SPACE_OLD`, is a
/// sequence of whole objects with no `HDR_MATCH_CTX` header, returning
/// `Err(word_idx)` at the first match context, unknown header or overrunning object.
///
/// Snapshot capture and load run it on the captured span so a borrowed snapshot
/// old space never holds a match context. It checks object layout only, not the
/// terms' roots or side tables, and it is not what keeps live code from writing a
/// borrowed span: matching writes go through the owner's copy-on-write old space.
pub fn validate_no_match_ctx_in_old_slice(words: &[RawWord]) -> Result<(), usize> {
    let mut idx = 0usize;
    while idx < words.len() {
        let w0 = words[idx];
        if (w0.0 & TAG_MASK) != TAG_HEADER {
            // 2-word `Cons` cell (`[head, tail]`).
            if idx + 2 > words.len() {
                return Err(idx);
            }
            idx += 2;
        } else {
            if (w0.0 & HDR_SUBTAG_MASK) == HDR_MATCH_CTX {
                return Err(idx);
            }
            let Some(layout) = decode_header_layout(w0.0) else {
                return Err(idx);
            };
            if layout.total_words == 0 || idx.saturating_add(layout.total_words) > words.len() {
                return Err(idx);
            }
            idx += layout.total_words;
        }
    }
    Ok(())
}

/// Calls `f` with each carrier a heap holds for the cold handle `(slot, generation)`
/// stored at `word`: a literal's from the heap's literal snapshot `lit` (or from `lit`'s
/// pool when the literal is newer than `lit`), any other from its custody table `cold`. A copy of the handle takes its own carrier from
/// these, so it stays alive after the literal's area is released.
pub fn for_each_cold_carrier(
    lit: &LiteralSnapshot,
    cold: &ColdCustodyTable,
    word: RawWord,
    slot: u32,
    generation: u32,
    mut f: impl FnMut(&ColdRef),
) {
    if !(word.is_direct_ptr() && word.ptr_space() == SPACE_LITERAL) {
        cold.carriers(slot, generation).for_each(f);
        return;
    }
    let mut visit = |carriers: Option<Arc<[ColdRef]>>| {
        let mut found = false;
        for carrier in carriers.iter().flat_map(|carriers| carriers.iter()) {
            let id = carrier.id();
            if id.slot_idx == slot && id.generation == generation {
                f(carrier);
                found = true;
            }
        }
        found
    };
    let idx = word.ptr_index();
    if !visit(lit.cold_carriers_at(idx)) {
        cold_path();
        visit(lit.later_cold_carriers_at(idx));
    }
}

/// Where a [`HeapMut`] stood at [`HeapMut::checkpoint`]: its allocation cursors, overflow
/// length, binary pressure, `needs_gc`, and the off-heap binary and cold-custody tables.
#[derive(Clone, Copy, Debug)]
pub struct HeapCheckpoint {
    young_top: usize,
    overflow_words: Option<usize>,
    bin_vheap_young: usize,
    needs_gc: bool,
    bins_mark: (u32, usize),
    cold_len: usize,
}

/// Mutable allocation and inspection context over an actor's generational heap
/// (`Young` bump arena + `split_at_mut(young_top)` + read-only `Old` slice + cold `OverflowScratch`).
pub struct HeapMut<'a> {
    pub young: &'a mut [RawWord],
    pub young_top: usize,
    pub old: &'a [RawWord],
    /// The literal snapshot this heap's `SPACE_LITERAL` pointers index, which also
    /// holds custody of the cold handles those literals name.
    pub lit: &'a LiteralSnapshot,
    pub bins: &'a mut OffHeapBinTable,
    /// Custody of the cold handles this heap names; see [`ColdCustodyTable`].
    pub cold: &'a mut ColdCustodyTable,
    pub bin_vheap_young: usize,
    pub bin_vheap_limit: usize,
    pub needs_gc: bool,
    pub overflow: Option<OverflowScratch>,
    /// Deferred writes to `SPACE_OLD` for rare `MatchLoc::Old` `HDR_MATCH_CTX` cursor updates,
    /// applied onto `RegionOwner::old` (promoting `OldSpace` into `OriginAlloc<Processes>`) when
    /// the scope closes so read-only `HeapMut` / BIF calls never clone `.rodata` `Old` slices!
    pub old_writes: Option<Vec<(usize, RawWord), OriginAlloc<Processes>>>,
    /// A newer literal snapshot this heap's owner adopts when the scope ends, so the
    /// process can read a literal pointer it was just handed (a `persistent_term`
    /// lookup). This scope already reads through it ([`Self::effective_lit`]). See
    /// [`Self::request_literals`].
    pub lit_upgrade: Option<LiteralSnapshot>,
}

impl<'a> HeapMut<'a> {
    /// Asks the owner to adopt `lit` once this scope ends, if it is newer than both
    /// the current snapshot and any earlier request. A newer snapshot of the pool
    /// answers every pointer the heap holds.
    pub fn request_literals(&mut self, lit: &LiteralSnapshot) {
        let current = self
            .lit_upgrade
            .as_ref()
            .map_or(self.lit.version(), |l| l.version().max(self.lit.version()));
        if lit.version() > current {
            self.lit_upgrade = Some(lit.clone());
        }
    }

    /// The literals this scope reads: the newest snapshot it was given or requested, so
    /// a literal pointer handed out mid-scope resolves before the owner adopts it.
    #[inline(always)]
    #[must_use]
    pub fn effective_lit(&self) -> &LiteralSnapshot {
        self.lit.newest(self.lit_upgrade.as_ref())
    }

    /// A read view of every term this scope can name: `Young`, `Old`,
    /// [`Self::effective_lit`] and overflow.
    #[inline]
    #[must_use]
    pub fn turn_read<'turn>(&self) -> TurnRead<'_, 'turn> {
        let young = &self.young[..self.young_top];
        TurnRead::new([young, self.old, self.effective_lit(), &[]], self.bins)
            .with_overflow(self.overflow.as_ref().map(|ov| ov.words.as_slice()))
    }

    /// Runs `f` over this heap with `lit` as its literal space. `lit` must be newer
    /// than the heap's own snapshot, so every literal pointer the heap holds still
    /// resolves.
    ///
    /// Restores cursor, pressure, overflow, deferred old writes, and pending literal
    /// upgrades via an RAII guard on both normal return and unwind.
    pub fn with_literal_view<R>(
        &mut self,
        lit: &LiteralSnapshot,
        f: impl FnOnce(&mut HeapMut<'_>) -> R,
    ) -> R {
        struct LiteralViewGuard<'s> {
            view: HeapMut<'s>,
            young_top: &'s mut usize,
            bin_vheap_young: &'s mut usize,
            needs_gc: &'s mut bool,
            overflow: &'s mut Option<OverflowScratch>,
            old_writes: &'s mut Option<Vec<(usize, RawWord), OriginAlloc<Processes>>>,
            lit_upgrade: &'s mut Option<LiteralSnapshot>,
        }
        impl Drop for LiteralViewGuard<'_> {
            fn drop(&mut self) {
                *self.young_top = self.view.young_top;
                *self.bin_vheap_young = self.view.bin_vheap_young;
                *self.needs_gc = self.view.needs_gc;
                *self.overflow = self.view.overflow.take();
                *self.old_writes = self.view.old_writes.take();
                *self.lit_upgrade = self.view.lit_upgrade.take();
            }
        }
        debug_assert!(lit.version() >= self.lit.version());
        let view = HeapMut {
            young: &mut *self.young,
            young_top: self.young_top,
            old: self.old,
            lit,
            bins: &mut *self.bins,
            cold: &mut *self.cold,
            bin_vheap_young: self.bin_vheap_young,
            bin_vheap_limit: self.bin_vheap_limit,
            needs_gc: self.needs_gc,
            overflow: self.overflow.take(),
            old_writes: self.old_writes.take(),
            lit_upgrade: self.lit_upgrade.take(),
        };
        let mut guard = LiteralViewGuard {
            view,
            young_top: &mut self.young_top,
            bin_vheap_young: &mut self.bin_vheap_young,
            needs_gc: &mut self.needs_gc,
            overflow: &mut self.overflow,
            old_writes: &mut self.old_writes,
            lit_upgrade: &mut self.lit_upgrade,
        };
        f(&mut guard.view)
    }

    /// Captures the allocation state a failed multi-step build returns to with
    /// [`Self::rewind`].
    ///
    /// Synchronous scopes only: no collection or table sweep may run between the
    /// checkpoint and its rewind (a `HeapMut` scope cannot collect, so any scope that
    /// only allocates through this view qualifies). Checkpoints rewind innermost first.
    #[must_use]
    pub fn checkpoint(&self) -> HeapCheckpoint {
        HeapCheckpoint {
            young_top: self.young_top,
            overflow_words: self.overflow.as_ref().map(|ov| ov.words.len()),
            bin_vheap_young: self.bin_vheap_young,
            needs_gc: self.needs_gc,
            bins_mark: self.bins.rewind_mark(),
            cold_len: self.cold.len(),
        }
    }

    /// Discards everything allocated since `checkpoint`: young and overflow words, the
    /// off-heap binary slots and cold-custody entries it acquired, and its binary
    /// pressure charge and `needs_gc` request. Nothing the heap held before survives
    /// changed, so a failed build leaves no custody behind for a later collection.
    pub fn rewind(&mut self, checkpoint: HeapCheckpoint) {
        self.young_top = checkpoint.young_top;
        match (checkpoint.overflow_words, self.overflow.as_mut()) {
            (Some(len), Some(ov)) => ov.words.truncate(len),
            (None, _) => self.overflow = None,
            (Some(_), None) => {}
        }
        self.bin_vheap_young = checkpoint.bin_vheap_young;
        self.needs_gc = checkpoint.needs_gc;
        self.bins.rewind_to(checkpoint.bins_mark);
        self.cold.rewind_to(checkpoint.cold_len);
    }

    /// Reads word `idx` from `SPACE_OLD`, observing any pending intra-scope `old_writes`.
    #[inline]
    pub fn read_old_word(&self, idx: usize) -> Option<RawWord> {
        if let Some(writes) = self.old_writes.as_ref() {
            for &(w_idx, val) in writes.iter().rev() {
                if w_idx == idx {
                    return Some(val);
                }
            }
        }
        self.old.get(idx).copied()
    }

    /// Queues a `SPACE_OLD` word update (used only by rare `MatchLoc::Old` `HDR_MATCH_CTX` advances).
    #[cold]
    pub fn write_old_word(&mut self, idx: usize, val: RawWord) {
        if idx < self.old.len() {
            self.old_writes
                .get_or_insert_with(|| Vec::with_capacity_in(2, OriginAlloc::new()))
                .push((idx, val));
        }
    }

    #[inline(always)]
    pub fn has_overflow(&self) -> bool {
        self.overflow.is_some()
    }

    #[inline(never)]
    #[cold]
    pub fn overflow_mut(&mut self) -> &mut OverflowScratch {
        cold_path();
        self.overflow
            .get_or_insert_with(|| OverflowScratch::with_capacity(FIRST_OVERFLOW_WORDS))
    }

    /// Makes the next `words` words of allocation infallible: `Young` has them free, or
    /// [`Self::try_reserve_overflow`] makes room. Returns `false` when neither can be had.
    ///
    /// A term that holds a spilled element spills too, so reserve overflow for it.
    #[must_use]
    pub fn try_reserve_words(&mut self, words: usize) -> bool {
        self.young.len().saturating_sub(self.young_top) >= words || self.try_reserve_overflow(words)
    }

    /// Makes room for `words` more overflow words. The isolate quota admits the whole
    /// growth of the buffer, which can exceed `words`, before it is allocated. Returns
    /// `false` when the quota or the allocator refuses.
    ///
    /// Call this before reserving quota for anything else: a reservation still pending on
    /// the thread would be spent on this buffer.
    #[cold]
    #[must_use]
    pub fn try_reserve_overflow(&mut self, words: usize) -> bool {
        let (len, capacity) = self
            .overflow
            .as_ref()
            .map_or((0, 0), |ov| (ov.words.len(), ov.words.capacity()));
        let Some(needed) = len.checked_add(words) else {
            return false;
        };
        if needed <= capacity {
            return true;
        }
        let target = needed
            .max(capacity.saturating_mul(2))
            .max(FIRST_OVERFLOW_WORDS);
        let growth = (target - capacity).saturating_mul(size_of::<RawWord>());
        if crate::quota::with_current_isolate_quota(|quota| quota.check_total_bytes(growth))
            == Some(false)
        {
            return false;
        }
        self.overflow
            .get_or_insert_with(|| OverflowScratch::with_capacity(0))
            .words
            .try_reserve_exact(target - len)
            .is_ok()
    }

    #[inline(always)]
    pub fn note_refc_bin_young(&mut self, byte_len: usize) {
        self.bin_vheap_young = self.bin_vheap_young.saturating_add(vheap_charge(byte_len));
        if self.bin_vheap_young > self.bin_vheap_limit {
            self.needs_gc = true;
        }
    }

    /// Splits `Young` into `(initialized_read_prefix, unallocated_write_suffix, &mut young_top)`
    /// via `slice::split_at_mut(young_top)`, allowing BIFs and opcodes to read an input term
    /// in `young[..young_top]` while simultaneously writing a transformed output into
    /// `young[young_top..]` with **zero temporary `Vec` copies** and **zero `unsafe`**.
    #[inline(always)]
    pub fn split_young_for_write(&mut self) -> Option<(&[RawWord], &mut [RawWord], &mut usize)> {
        let top = self.young_top;
        if top > self.young.len() {
            return None;
        }
        let (init, free) = self.young.split_at_mut(top);
        Some((init, free, &mut self.young_top))
    }

    #[inline(always)]
    pub fn space_slice(&self, word: u64) -> Option<&[RawWord]> {
        match ((word >> 3) as usize) & 0b11 {
            SPACE_YOUNG => self.young.get(..self.young_top),
            SPACE_OLD => Some(self.old),
            SPACE_LITERAL => Some(self.effective_lit()),
            _ => None,
        }
    }

    #[inline(always)]
    pub fn object_tail(&self, raw: RawWord, expected_ptr_tag: u64) -> Option<&[RawWord]> {
        let tag = raw.0 & TAG_MASK;
        if tag == expected_ptr_tag {
            let idx = (raw.0 >> 5) as usize;
            self.space_slice(raw.0)?.get(idx..)
        } else if let Some((orig_tag, idx)) = raw.as_overflow_ref() {
            cold_path();
            if orig_tag != expected_ptr_tag {
                return None;
            }
            self.overflow.as_ref()?.words.get(idx..)
        } else {
            None
        }
    }

    #[inline(always)]
    pub fn alloc_cons(&mut self, head: RawWord, tail: RawWord) -> RawWord {
        if ((head.0 & TAG_MASK) != dreamvm_core_word::TAG_OVERFLOW)
            && ((tail.0 & TAG_MASK) != dreamvm_core_word::TAG_OVERFLOW)
        {
            let top = self.young_top;
            if let Some(end) = top.checked_add(2)
                && let Some(dst) = self.young.get_mut(top..end)
            {
                dst[0] = head;
                dst[1] = tail;
                self.young_top = end;
                return RawWord::direct(TAG_CONS, SPACE_YOUNG, top);
            }
        }
        self.overflow_mut().alloc_cons(head, tail)
    }

    /// Allocates a proper byte list (`[b0, b1, ..., b_{n-1}]`) directly onto `self.young` in a
    /// single contiguous `2 * n`-word slice reservation written in forward memory order (`0`
    /// intermediate `Vec<RawWord>` or `DetachedTerm` staging), falling back to `OverflowScratch`
    /// cleanly when `young` lacks `2 * n` words.
    #[inline]
    pub fn alloc_byte_list(&mut self, bytes: &[u8]) -> RawWord {
        self.alloc_byte_list_with_tail(bytes, RawWord::NIL)
    }

    /// Allocates `[b0, b1, ..., b_{n-1} | tail]` directly onto `self.young` in a single `2 * n`-word
    /// reservation, falling back to `OverflowScratch` when `young` lacks space or `tail` is spilled.
    #[inline]
    pub fn alloc_byte_list_with_tail(&mut self, bytes: &[u8], tail: RawWord) -> RawWord {
        if bytes.is_empty() {
            return tail;
        }
        if (tail.0 & TAG_MASK) != dreamvm_core_word::TAG_OVERFLOW
            && let Some(words_needed) = bytes.len().checked_mul(2)
        {
            let top = self.young_top;
            if let Some(end) = top.checked_add(words_needed)
                && let Some(dst) = self.young.get_mut(top..end)
            {
                let n = bytes.len();
                let mut next_ptr = RawWord::direct(TAG_CONS, SPACE_YOUNG, top + 2).0;
                let (pairs, _) = dst.as_chunks_mut::<2>();
                for (pair, &b) in pairs[..n - 1].iter_mut().zip(&bytes[..n - 1]) {
                    pair[0] = RawWord::small(i64::from(b));
                    pair[1] = RawWord(next_ptr);
                    next_ptr += 2 << 5;
                }
                pairs[n - 1] = [RawWord::small(i64::from(bytes[n - 1])), tail];
                self.young_top = end;
                return RawWord::direct(TAG_CONS, SPACE_YOUNG, top);
            }
        }
        self.overflow_mut().alloc_byte_list_with_tail(bytes, tail)
    }

    /// Allocates a proper list `[elems[0], ..., elems[n-1]]` directly onto `self.young` in a
    /// single `2 * n`-word slice reservation written in forward memory order, falling back to
    /// `OverflowScratch` when `young` lacks space or any element carries `TAG_OVERFLOW`.
    #[inline]
    pub fn alloc_word_list(&mut self, elems: &[RawWord]) -> RawWord {
        if elems.is_empty() {
            return RawWord::NIL;
        }
        let any_overflow = elems
            .iter()
            .any(|w| (w.0 & TAG_MASK) == dreamvm_core_word::TAG_OVERFLOW);
        if !any_overflow && let Some(words_needed) = elems.len().checked_mul(2) {
            let top = self.young_top;
            if let Some(end) = top.checked_add(words_needed)
                && let Some(dst) = self.young.get_mut(top..end)
            {
                let n = elems.len();
                let mut next_ptr = RawWord::direct(TAG_CONS, SPACE_YOUNG, top + 2).0;
                let (pairs, _) = dst.as_chunks_mut::<2>();
                for (pair, &elem) in pairs[..n - 1].iter_mut().zip(&elems[..n - 1]) {
                    pair[0] = elem;
                    pair[1] = RawWord(next_ptr);
                    next_ptr += 2 << 5;
                }
                pairs[n - 1] = [elems[n - 1], RawWord::NIL];
                self.young_top = end;
                return RawWord::direct(TAG_CONS, SPACE_YOUNG, top);
            }
        }
        self.overflow_mut().alloc_word_list(elems)
    }

    #[inline(always)]
    pub fn alloc_tuple2(&mut self, a: RawWord, b: RawWord) -> RawWord {
        if ((a.0 & TAG_MASK) != dreamvm_core_word::TAG_OVERFLOW)
            && ((b.0 & TAG_MASK) != dreamvm_core_word::TAG_OVERFLOW)
        {
            let top = self.young_top;
            if let Some(end) = top.checked_add(3)
                && let Some(dst) = self.young.get_mut(top..end)
            {
                dst[0] = RawWord::tuple_header(2);
                dst[1] = a;
                dst[2] = b;
                self.young_top = end;
                return RawWord::direct(TAG_TUPLE, SPACE_YOUNG, top);
            }
        }
        self.overflow_mut().alloc_tuple2(a, b)
    }

    /// Boxes `elems` as a tuple. The arity is not checked: the caller must keep it
    /// within OTP's `MAX_ARITYVAL`, `(1 << 24) - 1`, as guest-facing builders do
    /// (`dreamvm_core_bif::term_ops::MAX_TUPLE_ARITY`). That limit is OTP's, and the
    /// bytecode's 24-bit tuple-element operand cannot index past it; the tuple header
    /// itself stores the arity in a 49-bit payload.
    pub fn alloc_tuple(&mut self, elems: &[RawWord]) -> RawWord {
        if elems.is_empty() {
            return RawWord::EMPTY_TUPLE;
        }
        let any_overflow = elems
            .iter()
            .any(|w| (w.0 & TAG_MASK) == dreamvm_core_word::TAG_OVERFLOW);
        if !any_overflow {
            let top = self.young_top;
            if let Some(end) = top.checked_add(1 + elems.len())
                && let Some(dst) = self.young.get_mut(top..end)
            {
                dst[0] = RawWord::tuple_header(elems.len());
                dst[1..].copy_from_slice(elems);
                self.young_top = end;
                return RawWord::direct(TAG_TUPLE, SPACE_YOUNG, top);
            }
        }
        self.overflow_mut().alloc_tuple(elems)
    }

    /// Boxes `val` behind a float header (overflow region when the young block is full).
    /// Callers pass a finite `f64`: the admission boundaries (ETF decoding, the native
    /// encoders, the Rustler bridge) reject non-finite values, and term order only
    /// defines a comparison for finite floats.
    pub fn alloc_float(&mut self, val: f64) -> RawWord {
        let top = self.young_top;
        if let Some(end) = top.checked_add(2)
            && let Some(dst) = self.young.get_mut(top..end)
        {
            dst[0] = RawWord::float_header();
            dst[1] = RawWord(val.to_bits());
            self.young_top = end;
            return RawWord::direct(TAG_BOXED, SPACE_YOUNG, top);
        }
        self.overflow_mut().alloc_float(val)
    }

    pub fn alloc_closure(
        &mut self,
        flags: u8,
        target_packed: u64,
        env_words: &[RawWord],
    ) -> RawWord {
        let any_overflow = env_words
            .iter()
            .any(|w| (w.0 & TAG_MASK) == dreamvm_core_word::TAG_OVERFLOW);
        if !any_overflow {
            let top = self.young_top;
            if let Some(end) = top.checked_add(2 + env_words.len())
                && let Some(dst) = self.young.get_mut(top..end)
            {
                dst[0] = RawWord::closure_header(env_words.len(), flags);
                dst[1] = RawWord(target_packed);
                dst[2..].copy_from_slice(env_words);
                self.young_top = end;
                return RawWord::direct(TAG_BOXED, SPACE_YOUNG, top);
            }
        }
        self.overflow_mut()
            .alloc_closure(flags, target_packed, env_words)
    }

    pub fn alloc_local_ref(&mut self, ref_id: u64) -> RawWord {
        let top = self.young_top;
        if let Some(end) = top.checked_add(2)
            && let Some(dst) = self.young.get_mut(top..end)
        {
            dst[0] = RawWord::local_ref_header();
            dst[1] = RawWord(ref_id);
            self.young_top = end;
            return RawWord::direct(TAG_BOXED, SPACE_YOUNG, top);
        }
        self.overflow_mut().alloc_local_ref(ref_id)
    }
}

/// A process's `max_heap_size` setting (`erts_max_heap_size`, `erl_gc.c`), in words.
/// A `size` of `0` means no limit.
///
/// [`Self::pack`] keeps the low 61 bits of `size` beside the three flags; every
/// size the `max_heap_size` option parser accepts (a non-negative small integer)
/// fits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MaxHeapSize {
    pub size: u64,
    pub kill: bool,
    pub error_logger: bool,
    pub include_shared_binaries: bool,
}

impl MaxHeapSize {
    /// OTP's `H_MAX_FLAGS`: no limit, kill and log on, shared binaries excluded.
    pub const DEFAULT: Self = Self {
        size: 0,
        kill: true,
        error_logger: true,
        include_shared_binaries: false,
    };

    /// One word, for settings mirrored in an atomic.
    #[must_use]
    pub const fn pack(self) -> u64 {
        (self.size << 3)
            | (self.kill as u64)
            | ((self.error_logger as u64) << 1)
            | ((self.include_shared_binaries as u64) << 2)
    }

    #[must_use]
    pub const fn unpack(word: u64) -> Self {
        Self {
            size: word >> 3,
            kill: word & 1 != 0,
            error_logger: word & 2 != 0,
            include_shared_binaries: word & 4 != 0,
        }
    }
}

impl Default for MaxHeapSize {
    fn default() -> Self {
        Self::DEFAULT
    }
}

/// Reduction cost charged for a garbage collection, monotonic in live words and bounded.
#[must_use]
pub fn gc_cost(live_words: usize, _resize_words: usize) -> u32 {
    (live_words / 16).clamp(1, i32::MAX as usize) as u32
}

/// The next binary virtual heap limit, in bytes, for `used` surviving bytes.
///
/// Above 75% of `limit` (raised to at least `min`), it grows repeatedly by the
/// larger of half the current limit and `4096` bytes until `used` is within 75%,
/// saturating at `usize::MAX`. Below 25% it halves once. The result is never
/// below `min`.
#[must_use]
pub fn next_vheap_size(used: usize, limit: usize, min: usize) -> usize {
    // 75% of `n`, rounded down, without overflowing.
    let three_quarters = |n: usize| n - n.div_ceil(4);
    let mut next = limit.max(min);
    if used > three_quarters(next) {
        while used > three_quarters(next) {
            let grown = next.saturating_add(next / 2).max(next.saturating_add(4096));
            if grown <= next {
                break;
            }
            next = grown;
        }
    } else if used < next / 4 {
        next /= 2;
    }
    next.max(min)
}

/// A young-generation allocation point that [`RegionOwner::rewind_young`] returns to,
/// including side-table checkpoints for newly acquired off-heap binaries and cold custody.
#[derive(Clone, Copy, Debug)]
pub struct YoungMark {
    top: usize,
    len: usize,
    capacity: usize,
    bin_vheap_young: usize,
    needs_gc: bool,
    gc_count: u32,
    bins_mark: (u32, usize),
    cold_len: usize,
}

/// Generational per-actor memory owner backed by `Vec<RawWord, OriginAlloc<Processes>>`
/// (with quota-preserving [`OldSpace`] supporting zero-copy `.rodata` snapshot restoration).
pub struct RegionOwner {
    pub young: ProcWordVec,
    pub young_top: usize,
    /// Words below `young_mature_limit` survived the previous minor collection and
    /// promote to `old` on the next minor collection.
    pub young_mature_limit: usize,
    /// Secondary young semi-space allocated lazily on the first collection (`0 B` when idle).
    pub spare_young: ProcWordVec,
    pub old: OldSpace,
    pub old_top: usize,
    pub lit: LiteralSnapshot,
    pub bins: OffHeapBinTable,
    pub cold: ColdCustodyTable,
    pub bin_vheap_young: usize,
    pub bin_vheap_old: usize,
    /// Young binary virtual heap threshold in bytes.
    pub bin_vheap_limit: usize,
    /// Old binary virtual heap threshold in bytes.
    pub bin_old_vheap_limit: usize,
    pub needs_gc: bool,
    /// Minor collections since the last full sweep.
    pub minor_gc_count: u16,
    /// Every collection this heap has run, minor and full, wrapping; never reset.
    pub gc_count: u32,
    /// Inline group leader (`RawWord::NIL` when unset; may hold an immediate local PID
    /// or a boxed external PID rooted on this heap).
    pub group_leader: RawWord,
    /// Lazy process dictionary (`None` = `0 B` heap until first `put/2`; rooted across GC).
    pub process_dict: ThinProcDict,
    /// Monotonic physical allocation counter `(before_gc_words, high_water)`, allocated
    /// lazily only when `allocated_words()` (`call_memory` profiling) is queried.
    alloc_counter: Option<Box<(u64, usize), OriginAlloc<Processes>>>,
}

fn alloc_zeroed_proc_vec(len: usize) -> ProcWordVec {
    let mut vec: ProcWordVec = Vec::with_capacity_in(len, OriginAlloc::new());
    vec.resize(len, RawWord(0));
    vec
}

impl RegionOwner {
    pub fn with_capacity(young_cap: usize, old_cap: usize) -> Self {
        Self::with_literals(young_cap, old_cap, LiteralSnapshot::empty())
    }

    pub fn with_literals(young_cap: usize, old_cap: usize, lit: LiteralSnapshot) -> Self {
        Self {
            young: alloc_zeroed_proc_vec(young_cap),
            young_top: 0,
            young_mature_limit: 0,
            spare_young: Vec::new_in(OriginAlloc::new()),
            old: OldSpace::with_capacity(old_cap),
            old_top: 0,
            lit,
            bins: OffHeapBinTable::new(),
            cold: ColdCustodyTable::new(),
            bin_vheap_young: 0,
            bin_vheap_old: 0,
            bin_vheap_limit: DEFAULT_BIN_VHEAP_LIMIT,
            bin_old_vheap_limit: DEFAULT_BIN_VHEAP_LIMIT,
            needs_gc: false,
            minor_gc_count: 0,
            gc_count: 0,
            group_leader: RawWord::NIL,
            process_dict: None,
            alloc_counter: None,
        }
    }

    /// Rehydrates a resident actor heap from a compacted `OldSpace` snapshot (`StaticBorrowed`
    /// or `SharedSlice`) with a small `young_cap` nursery and no copies of `OldSpace`.
    /// Counts the visible bytes of each old refc wrapper in the validated word slice.
    #[must_use]
    pub fn from_snapshot_old_space(young_cap: usize, old: OldSpace, lit: LiteralSnapshot) -> Self {
        let old_top = old.len();
        let mut bin_vheap_old = 0usize;
        let mut at = 0;
        while let Some(&first) = old.get(at) {
            if first.tag() == TAG_HEADER {
                let layout = decode_header_layout(first.0).expect("validated snapshot header");
                if layout.marks_refc_bin {
                    bin_vheap_old = bin_vheap_old
                        .saturating_add(vheap_charge(RawWord::header_payload(first.0)));
                }
                at += layout.total_words;
            } else {
                at += 2;
            }
        }
        Self {
            young: alloc_zeroed_proc_vec(young_cap),
            young_top: 0,
            young_mature_limit: 0,
            spare_young: Vec::new_in(OriginAlloc::new()),
            old,
            old_top,
            lit,
            bins: OffHeapBinTable::new(),
            cold: ColdCustodyTable::new(),
            bin_vheap_young: 0,
            bin_vheap_old,
            bin_vheap_limit: DEFAULT_BIN_VHEAP_LIMIT,
            bin_old_vheap_limit: DEFAULT_BIN_VHEAP_LIMIT,
            needs_gc: false,
            minor_gc_count: 0,
            gc_count: 0,
            group_leader: RawWord::NIL,
            process_dict: None,
            alloc_counter: None,
        }
    }

    /// Applies deferred `old_writes` queued on a [`HeapMut`], promoting `OldSpace` to `Owned` on demand.
    /// Like [`OldSpace::write_word`], a write outside the live `0..old_top` span is ignored.
    #[cold]
    pub fn apply_old_writes(&mut self, writes: &[(usize, RawWord)]) {
        if writes.is_empty() {
            return;
        }
        let old_top = self.old_top;
        let vec = self.old.make_owned_mut(old_top);
        for &(idx, val) in writes {
            if idx < old_top
                && let Some(slot) = vec.get_mut(idx)
            {
                *slot = val;
            }
        }
    }

    /// Returns this process's explicit group leader, or `None` when unset (`NIL`).
    #[inline(always)]
    #[must_use]
    pub fn group_leader_opt(&self) -> Option<RawWord> {
        (!self.group_leader.is_nil()).then_some(self.group_leader)
    }

    /// Sets this process's group leader word (`RawWord::NIL` clears it).
    #[inline(always)]
    pub fn set_group_leader_raw(&mut self, gl: RawWord) {
        self.group_leader = gl;
    }

    /// Read-only slice view of this process's dictionary (`&[]` when empty, `0` allocs).
    #[inline(always)]
    #[must_use]
    pub fn process_dict_slice(&self) -> &[(RawWord, RawWord)] {
        self.process_dict.as_deref().map_or(&[], Vec::as_slice)
    }

    /// Mutable vector view of this process's dictionary, allocating lazily on first write.
    #[inline]
    pub fn process_dict_vec_mut(&mut self) -> &mut ProcDictVec {
        self.process_dict
            .get_or_insert_with(|| Box::new_in(Vec::new_in(OriginAlloc::new()), OriginAlloc::new()))
    }

    /// Removes entry `idx` from the process dictionary (`swap_remove`), freeing the backing
    /// box when the last entry is removed.
    #[inline]
    pub fn remove_process_dict_at(&mut self, idx: usize) -> Option<(RawWord, RawWord)> {
        let dict = self.process_dict.as_deref_mut()?;
        if idx >= dict.len() {
            return None;
        }
        let pair = dict.swap_remove(idx);
        if dict.is_empty() {
            self.process_dict = None;
        }
        Some(pair)
    }

    /// Drains and frees the process dictionary (`erlang:erase/0`), returning its pairs.
    #[inline]
    pub fn take_process_dict(&mut self) -> Vec<(RawWord, RawWord)> {
        match self.process_dict.take() {
            Some(b) => b.to_vec(),
            None => Vec::new(),
        }
    }

    /// Appends `group_leader` (if set) and all `process_dict` words into `out` for
    /// literal-area scans (`references_literal_area` / `copy_literal_area`).
    pub fn push_meta_roots(&self, out: &mut Vec<RawWord>) {
        if !self.group_leader.is_nil() {
            out.push(self.group_leader);
        }
        for &(k, v) in self.process_dict_slice() {
            out.push(k);
            out.push(v);
        }
    }

    /// Writes relocated words back in [`Self::push_meta_roots`] order.
    pub fn write_back_meta_roots(&mut self, words: &[RawWord]) {
        let mut cur = 0usize;
        if !self.group_leader.is_nil() {
            self.group_leader = words[cur];
            cur += 1;
        }
        if let Some(dict) = self.process_dict.as_deref_mut() {
            for pair in dict.iter_mut() {
                pair.0 = words[cur];
                pair.1 = words[cur + 1];
                cur += 2;
            }
        }
    }

    /// Snapshot of the lazy `call_memory` allocation counter, if active.
    #[inline]
    #[must_use]
    pub fn alloc_counter_snapshot(&self) -> Option<(u64, usize)> {
        self.alloc_counter.as_deref().copied()
    }

    /// Restores a previously snapshotted `call_memory` allocation counter.
    #[inline]
    pub fn restore_alloc_counter(&mut self, snap: Option<(u64, usize)>) {
        self.alloc_counter = snap.map(|v| Box::new_in(v, OriginAlloc::new()));
    }

    /// Physical words allocated on this heap since `call_memory` first queried it (`O(1)`).
    #[inline]
    pub fn allocated_words(&mut self) -> u64 {
        let top = self.young_top;
        let (before_gc, high_water) = **self
            .alloc_counter
            .get_or_insert_with(|| Box::new_in((0, top), OriginAlloc::new()));
        before_gc.saturating_add(top.saturating_sub(high_water) as u64)
    }

    /// Updates the `O(1)` physical allocation counter across a collection.
    #[inline]
    fn note_collected_allocation(&mut self, survivors: usize, overflow: Option<&OverflowScratch>) {
        if let Some(counter) = self.alloc_counter.as_deref_mut() {
            let (before_gc, high_water) = counter;
            let fresh = self
                .young_top
                .saturating_sub(*high_water)
                .saturating_add(overflow.map_or(0, |ov| ov.words.len()));
            *before_gc = before_gc.saturating_add(fresh as u64);
            *high_water = survivors;
        }
    }

    /// Resizes `young` to `words` (at least `young_top`). Only shrinks backing capacity when
    /// `shrink_backing` is set (hibernation or extreme contraction).
    pub fn resize_young(&mut self, words: usize, shrink_backing: bool) {
        let target = words.max(self.young_top);
        self.young.resize(target, RawWord(0));
        if shrink_backing {
            self.young.shrink_to_fit();
        }
    }

    /// Current young-space capacity in words.
    #[inline(always)]
    pub fn young_words(&self) -> usize {
        self.young.len()
    }

    /// Free words currently available in `young`.
    #[inline(always)]
    pub fn young_free_words(&self) -> usize {
        self.young.len().saturating_sub(self.young_top)
    }

    /// Ensures at least `words` free slots exist at `young_top`, growing `young` in place
    /// when necessary.
    #[inline]
    pub fn reserve_young(&mut self, words: usize) {
        if self.young_free_words() < words {
            cold_path();
            self.grow_young(words);
        }
    }

    /// Grows `young` in place so at least `words` free slots are available past `young_top`.
    pub fn grow_young(&mut self, words: usize) {
        let growth = self.young_growth(words);
        if growth > 0 {
            self.young.resize(self.young.len() + growth, RawWord(0));
        }
    }

    /// The words [`Self::grow_young`] adds to `young` to make room for `words`.
    #[must_use]
    pub fn young_growth(&self, words: usize) -> usize {
        let needed = self.young_top.saturating_add(words);
        if needed > self.young.len() {
            needed.max(self.young.len().saturating_mul(2)).max(64) - self.young.len()
        } else {
            0
        }
    }

    /// Bump-allocates `words` on `young`, growing in place if needed, returning the start index.
    #[inline]
    pub fn alloc_young(&mut self, words: usize) -> usize {
        self.reserve_young(words);
        let idx = self.young_top;
        self.young_top += words;
        idx
    }

    /// Appends a BIF's spilled `OverflowScratch` onto `young` (growing `young` in place) and
    /// redirects all `TAG_OVERFLOW` pointers within `young[from..young_top]` and `roots`.
    ///
    /// `overflow` is the spill of the same BIF that allocated `young[from..]`, and
    /// `from` is the start of an object, so the scan walks whole objects.
    pub fn absorb_overflow(
        &mut self,
        overflow: OverflowScratch,
        from: usize,
        roots: &mut [RawWord],
    ) {
        let words = overflow.words.len();
        self.reserve_young(words);
        let base = self.young_top;
        self.young[base..base + words].copy_from_slice(&overflow.words);
        self.young_top = base + words;
        let redirect = |word: RawWord| match word.as_overflow_ref() {
            Some((tag, idx)) => RawWord::direct(tag, SPACE_YOUNG, base + idx),
            None => word,
        };
        let objects = &mut self.young[from..self.young_top];
        let mut at = 0;
        while at < objects.len() {
            let first = objects[at];
            if (first.0 & TAG_MASK) != TAG_HEADER {
                objects[at] = redirect(objects[at]);
                objects[at + 1] = redirect(objects[at + 1]);
                at += 2;
            } else {
                let layout =
                    decode_header_layout(first.0).expect("valid header at a BIF-allocated object");
                for word in &mut objects[at + layout.traced_start..at + layout.traced_end] {
                    *word = redirect(*word);
                }
                at += layout.total_words;
            }
        }
        for root in roots {
            *root = redirect(*root);
        }
    }

    /// Marks the current young allocation point (including off-heap binary and cold-custody tables).
    ///
    /// Intended for synchronous single-turn rollback scopes with no intervening collection;
    /// if a collection runs before [`Self::rewind_young`], the rewind is ignored (`false`).
    #[must_use]
    pub fn young_mark(&self) -> YoungMark {
        YoungMark {
            top: self.young_top,
            len: self.young.len(),
            capacity: self.young.capacity(),
            bin_vheap_young: self.bin_vheap_young,
            needs_gc: self.needs_gc,
            gc_count: self.gc_count,
            bins_mark: self.bins.rewind_mark(),
            cold_len: self.cold.len(),
        }
    }

    /// Discards everything allocated on `young` (and any off-heap binary slots or cold-custody
    /// entries newly acquired since `mark`), unless a collection has run since.
    ///
    /// `mark` must come from [`Self::young_mark`] on this owner, and marks are
    /// rewound innermost first; only the collection count is checked.
    pub fn rewind_young(&mut self, mark: YoungMark) -> bool {
        if self.gc_count != mark.gc_count {
            return false;
        }
        self.young_top = mark.top;
        self.young.truncate(mark.len);
        self.young.shrink_to(mark.capacity);
        self.bin_vheap_young = mark.bin_vheap_young;
        self.needs_gc = mark.needs_gc;
        self.bins.rewind_to(mark.bins_mark);
        self.cold.rewind_to(mark.cold_len);
        true
    }

    #[inline(always)]
    pub fn young_used(&self) -> usize {
        self.young_top
    }

    /// Bump limit for compiled code: the full length of `young`.
    #[inline(always)]
    pub fn young_alloc_limit(&self) -> usize {
        self.young.len()
    }

    /// Whether `young` has fewer than `need` free words.
    #[inline(always)]
    pub fn heap_lacks(&self, need: usize) -> bool {
        self.young_top.saturating_add(need) > self.young.len()
    }

    /// Physical total heap words currently provisioned across `young` and `old`.
    #[inline(always)]
    pub fn total_heap_words(&self) -> usize {
        self.young.len() + self.old.len()
    }

    #[inline(always)]
    pub fn old_used(&self) -> usize {
        self.old_top
    }

    #[inline(always)]
    pub fn offheap_bin_count(&self) -> usize {
        self.bins.active_count()
    }

    #[inline(always)]
    pub fn note_refc_bin_young(&mut self, byte_len: usize) {
        self.bin_vheap_young = self.bin_vheap_young.saturating_add(vheap_charge(byte_len));
        if self.bin_vheap_young > self.bin_vheap_limit {
            self.needs_gc = true;
        }
    }

    #[inline(always)]
    pub fn should_trigger_minor_gc(&self, required_young_words: usize) -> bool {
        self.needs_gc
            || self.young_top.saturating_add(required_young_words) > self.young.len()
            || self.bin_vheap_young > self.bin_vheap_limit
    }

    /// Adopts `lit` if it is newer than the current literal snapshot. Between two
    /// snapshots of one pool only reclaimed ranges differ, and a heap holds no pointer
    /// into one, so this never changes what a literal pointer on this heap names.
    #[inline(always)]
    pub fn adopt_literals(&mut self, lit: &LiteralSnapshot) {
        if lit.is_newer_than(&self.lit) {
            self.lit = lit.clone();
        }
    }

    /// Adopts `pool`'s latest published snapshot if it is newer ([`LiteralPool::refresh`]).
    #[inline(always)]
    pub fn refresh_literals(&mut self, pool: &LiteralPool) {
        pool.refresh(&mut self.lit);
    }

    #[inline(always)]
    pub fn set_literals(&mut self, lit: LiteralSnapshot) {
        self.lit = lit;
    }

    /// Applies deferred cursor changes, old writes and literal adoption on normal return,
    /// regardless of the returned value. The callback borrows the live binary and
    /// custody tables, whose changes take effect immediately. A callback that can unwind
    /// after changing those tables must protect its partial changes.
    #[inline(always)]
    pub fn with_heap_mut<R>(
        &mut self,
        f: impl FnOnce(&mut HeapMut<'_>) -> R,
    ) -> Option<(R, Option<OverflowScratch>)> {
        let old = self.old.get(..self.old_top)?;
        let mut ctx = HeapMut {
            young: &mut self.young,
            young_top: self.young_top,
            old,
            lit: &self.lit,
            bins: &mut self.bins,
            cold: &mut self.cold,
            bin_vheap_young: self.bin_vheap_young,
            bin_vheap_limit: self.bin_vheap_limit,
            needs_gc: self.needs_gc,
            overflow: None,
            old_writes: None,
            lit_upgrade: None,
        };
        let out = f(&mut ctx);
        let overflow = ctx.overflow;
        let old_writes = ctx.old_writes;
        let lit_upgrade = ctx.lit_upgrade;
        self.young_top = ctx.young_top;
        self.bin_vheap_young = ctx.bin_vheap_young;
        self.needs_gc = ctx.needs_gc;
        if let Some(writes) = old_writes {
            self.apply_old_writes(&writes);
        }
        if let Some(lit) = lit_upgrade {
            self.adopt_literals(&lit);
        }
        Some((out, overflow))
    }

    /// Executes a series of young bump allocations. The cursor rewinds if the callback
    /// returns `None` or unwinds. The callback may only bump Young and initialize the new
    /// words. Publish the resulting terms after the transaction succeeds.
    #[inline]
    pub fn try_transactional_young<T>(
        &mut self,
        f: impl FnOnce(&mut Self) -> Option<T>,
    ) -> Option<T> {
        let saved_top = self.young_top;
        let mut guard = DropGuard::new(self, move |owner| {
            owner.young_top = saved_top;
        });
        let out = f(&mut guard)?;
        let _ = DropGuard::dismiss(guard);
        Some(out)
    }

    /// Appends a sorted flatmap keys tuple (an ordinary tuple) into the literal pool
    /// (reserving index `0` as `Nil`). No keys yield the immediate empty tuple.
    ///
    /// Private-literal authority: the result lives in this region's literal snapshot
    /// for the snapshot's lifetime, and every key word must be an immediate or a
    /// reference already inside that snapshot; nothing here interns or relocates
    /// subterms.
    pub fn intern_literal_key_tuple(&mut self, keys: &[RawWord]) -> RawWord {
        if keys.is_empty() {
            return RawWord::EMPTY_TUPLE;
        }
        let mut vec = self.lit.to_vec();
        if vec.is_empty() {
            vec.push(RawWord::nil());
        }
        let mut sorted = keys.to_vec();
        sorted.sort_by(|a, b| a.immediate_key_cmp(*b));
        let idx = vec.len();
        vec.push(RawWord::tuple_header(sorted.len()));
        vec.extend_from_slice(&sorted);
        self.lit = self.lit.extended(vec);
        RawWord::direct(TAG_TUPLE, SPACE_LITERAL, idx)
    }

    /// Appends a `FlatMap` into the literal pool (e.g. compile-time Elixir `%Struct{}` template).
    ///
    /// `keys_word` must be a keys tuple produced by [`RegionOwner::intern_literal_key_tuple`]
    /// (or the immediate empty tuple), and `vals` must be pre-aligned to that sorted key
    /// order — sorting keys separately does not align values automatically. Values must be
    /// immediates or references already inside this literal snapshot.
    pub fn intern_literal_flatmap(&mut self, keys_word: RawWord, vals: &[RawWord]) -> RawWord {
        let mut vec = self.lit.to_vec();
        if vec.is_empty() {
            vec.push(RawWord::nil());
        }
        let flags =
            if (keys_word.0 & TAG_MASK) == TAG_TUPLE && keys_word.ptr_space() == SPACE_LITERAL {
                let idx = keys_word.ptr_index();
                vec.get(idx + 1..idx + 1 + vals.len())
                    .map_or(0, compute_flatmap_flags)
            } else if keys_word == RawWord::EMPTY_TUPLE {
                compute_flatmap_flags(&[])
            } else {
                0
            };
        let idx = vec.len();
        vec.push(RawWord::flatmap_header(vals.len(), flags));
        vec.push(keys_word);
        vec.extend_from_slice(vals);
        self.lit = self.lit.extended(vec);
        RawWord::direct(TAG_BOXED, SPACE_LITERAL, idx)
    }

    /// Appends an inline `HeapBin` literal into the literal pool. This helper always
    /// writes the inline form: `bytes` is expected to respect the canonical on-heap
    /// binary limit (`ON_HEAP_BIN_LIMIT`, 64 bytes), and longer payloads are neither
    /// validated nor rerouted to refc storage here.
    pub fn intern_literal_heap_bin(&mut self, bytes: &[u8]) -> RawWord {
        let mut vec = self.lit.to_vec();
        if vec.is_empty() {
            vec.push(RawWord::nil());
        }
        let idx = vec.len();
        vec.push(RawWord::heap_bin_header(bytes.len()));
        pack_bytes_le_into_std_vec(&mut vec, bytes);
        self.lit = self.lit.extended(vec);
        RawWord::direct(TAG_BOXED, SPACE_LITERAL, idx)
    }

    /// Validates slice prefix invariants ONCE when opening a turn read scope.
    #[inline(always)]
    pub fn with_turn_read<R>(
        &self,
        raw_root: RawWord,
        f: impl for<'turn> FnOnce(&TurnRead<'_, 'turn>, BrandWord<'turn>) -> R,
    ) -> Option<R> {
        self.with_turn_read_detached(raw_root, &[], f)
    }

    /// Opens a turn read scope with an explicit `SPACE_DETACHED` (`0b11`) slab. The
    /// slab shares this region's binary table, so it fits storage whose words and
    /// off-heap custody live together (as for in-region ETS slabs); a `DetachedRow`
    /// owning its own backing needs a joint words-and-bins read authority instead.
    /// `raw_root` must resolve within the region's live prefixes or the slab.
    #[inline(always)]
    pub fn with_turn_read_detached<R>(
        &self,
        raw_root: RawWord,
        detached: &[RawWord],
        f: impl for<'turn> FnOnce(&TurnRead<'_, 'turn>, BrandWord<'turn>) -> R,
    ) -> Option<R> {
        let young = self.young.get(..self.young_top)?;
        let old = self.old.get(..self.old_top)?;
        let read = TurnRead::new([young, old, &self.lit, detached], &self.bins);
        let root = BrandWord::from_raw_unchecked_brand(raw_root);
        Some(f(&read, root))
    }

    /// Allocates a cons cell directly on `Young`, or `None` when `young` lacks two
    /// words. Unlike the `HeapMut` allocators there is no `OverflowScratch` fallback.
    #[inline(always)]
    pub fn try_alloc_cons(&mut self, head: RawWord, tail: RawWord) -> Option<RawWord> {
        let top = self.young_top;
        let end = top.checked_add(2)?;
        let slot = self.young.get_mut(top..end)?;
        slot[0] = head;
        slot[1] = tail;
        self.young_top = end;
        Some(RawWord::direct(TAG_CONS, SPACE_YOUNG, top))
    }

    /// Attempts to allocate `[b0, ..., b_{n-1}]` contiguously onto `self.young` without growing.
    #[inline]
    pub fn try_alloc_byte_list(&mut self, bytes: &[u8]) -> Option<RawWord> {
        if bytes.is_empty() {
            return Some(RawWord::NIL);
        }
        let words_needed = bytes.len().checked_mul(2)?;
        let top = self.young_top;
        let end = top.checked_add(words_needed)?;
        let dst = self.young.get_mut(top..end)?;
        let n = bytes.len();
        let mut next_ptr = RawWord::direct(TAG_CONS, SPACE_YOUNG, top + 2).0;
        let (pairs, _) = dst.as_chunks_mut::<2>();
        for (pair, &b) in pairs[..n - 1].iter_mut().zip(&bytes[..n - 1]) {
            pair[0] = RawWord::small(i64::from(b));
            pair[1] = RawWord(next_ptr);
            next_ptr += 2 << 5;
        }
        pairs[n - 1] = [RawWord::small(i64::from(bytes[n - 1])), RawWord::NIL];
        self.young_top = end;
        Some(RawWord::direct(TAG_CONS, SPACE_YOUNG, top))
    }

    /// Allocates a two-element tuple directly on `Young`, or `None` when `young`
    /// lacks three words. No `OverflowScratch` fallback.
    #[inline(always)]
    pub fn try_alloc_tuple2(&mut self, a: RawWord, b: RawWord) -> Option<RawWord> {
        let top = self.young_top;
        let end = top.checked_add(3)?;
        let slot = self.young.get_mut(top..end)?;
        slot[0] = RawWord::tuple_header(2);
        slot[1] = a;
        slot[2] = b;
        self.young_top = end;
        Some(RawWord::direct(TAG_TUPLE, SPACE_YOUNG, top))
    }

    /// Allocates a tuple directly on `Young`, or `None` when `young` lacks room. No
    /// `OverflowScratch` fallback. A zero-arity call writes a header word and returns
    /// a pointer-form empty tuple rather than the immediate `RawWord::EMPTY_TUPLE`
    /// canonical form.
    pub fn try_alloc_tuple(&mut self, elems: &[RawWord]) -> Option<RawWord> {
        let top = self.young_top;
        let end = top.checked_add(1 + elems.len())?;
        let slot = self.young.get_mut(top..end)?;
        slot[0] = RawWord::tuple_header(elems.len());
        slot[1..].copy_from_slice(elems);
        self.young_top = end;
        Some(RawWord::direct(TAG_TUPLE, SPACE_YOUNG, top))
    }

    /// Allocates a refc binary whose two young words point at freshly admitted backing.
    /// The young extent is checked first, so a `None` return has not charged backing;
    /// a `Some` return owns the admitted backing and its vheap charge.
    pub fn try_alloc_refc_bin(&mut self, bytes: &[u8]) -> Option<RawWord> {
        let top = self.young_top;
        let end = top.checked_add(2)?;
        if end > self.young.len() {
            return None;
        }
        let bin_id = self.bins.alloc_shared_bytes(bytes);
        let slot = self.young.get_mut(top..end)?;
        slot[0] = RawWord::refc_bin_header(bytes.len());
        slot[1] = RawWord(bin_id as u64);
        self.young_top = end;
        self.note_refc_bin_young(bytes.len());
        Some(RawWord::direct(TAG_BOXED, SPACE_YOUNG, top))
    }

    /// Single-pass 4-Phase Generational Cheney Copying Minor GC + `OverflowScratch` DAG Promotion.
    pub fn collect_minor(
        &mut self,
        roots: &mut [RawWord],
        overflow: Option<&OverflowScratch>,
    ) -> MinorGcStats {
        let young_words = self.young.len();
        self.collect_minor_slices(&mut [roots], overflow, young_words)
    }

    /// In-place slice-root Minor GC (`0` root `Vec` allocations).
    pub fn collect_minor_slices(
        &mut self,
        root_slices: &mut [&mut [RawWord]],
        overflow: Option<&OverflowScratch>,
        young_words: usize,
    ) -> MinorGcStats {
        self.collect_minor_visit(overflow, young_words, |relocate| {
            for slice in root_slices.iter_mut() {
                for root in slice.iter_mut() {
                    relocate(root);
                }
            }
        })
    }

    /// Visitor Minor GC without root staging: invokes `visit_roots` once with an
    /// in-place root-relocation callback (no root `Vec` is built), then runs a
    /// single-pass Cheney scan over `to_space` and `old`. The callback must visit
    /// every live root slot exactly once and must not unwind. First reuse or growth
    /// may still allocate to-space, and spilled terms allocate an index-aligned
    /// forwarder, so only the root staging claim is `0`.
    pub fn collect_minor_visit(
        &mut self,
        overflow: Option<&OverflowScratch>,
        young_words: usize,
        visit_roots: impl FnOnce(&mut dyn FnMut(&mut RawWord)),
    ) -> MinorGcStats {
        self.bins.begin_minor_gc();
        self.cold.begin_minor_gc();
        let track_cold = !self.cold.is_empty();

        let mut to_space = core::mem::replace(
            &mut self.spare_young,
            Vec::new_in(OriginAlloc::<Processes>::new()),
        );
        let survivors_max = self.young_top + overflow.map_or(0, |ov| ov.words.len());
        to_space.resize(young_words.max(survivors_max), RawWord(0));

        let mut to_top: usize = 0;
        let mut young_scan: usize = 0;
        let mut old_scan: usize = self.old_top;
        let mature_limit = self.young_mature_limit;

        let mut ov_forward: ProcWordVec = match overflow {
            Some(ov) => alloc_zeroed_proc_vec(ov.words.len()),
            None => Vec::new_in(OriginAlloc::new()),
        };

        let mut stats = MinorGcStats::default();
        let mut surviving_vheap_young: usize = 0;

        {
            let from_young = &mut self.young[..self.young_top];
            // Only promote `OldSpace` to `Owned(ProcWordVec)` when `mature_limit > 0` (meaning mature
            // young survivors can actually be appended to `old_space`!). On the first Minor GC after
            // `CoreVm::from_snapshot`, `mature_limit == 0`, so `StaticBorrowed` stays in `.rodata`
            // with `0` `OriginAlloc<Processes>` copies!
            let mut dummy_old: ProcWordVec = Vec::new_in(OriginAlloc::new());
            let old_vec: &mut ProcWordVec = if mature_limit > 0 {
                self.old.make_owned_mut(self.old_top)
            } else {
                &mut dummy_old
            };

            // Phase 1: Relocate root set in place (with iterative cons-spine evacuation).
            {
                let old_top = &mut self.old_top;
                let mut relocate_root = |root: &mut RawWord| {
                    *root = relocate_one(
                        *root,
                        from_young,
                        mature_limit,
                        &mut to_space,
                        &mut to_top,
                        &mut young_scan,
                        old_vec,
                        old_top,
                        &mut old_scan,
                        overflow,
                        &mut ov_forward,
                        &mut stats,
                    );
                };
                visit_roots(&mut relocate_root);
                if !self.group_leader.is_nil() {
                    relocate_root(&mut self.group_leader);
                }
                if let Some(dict) = self.process_dict.as_deref_mut() {
                    for (k, v) in dict.iter_mut() {
                        relocate_root(k);
                        relocate_root(v);
                    }
                }
            }

            // Phases 2 & 3: Single-pass Cheney transitive scan over `to_space` and newly tenured `Old`.
            // Every evacuated `TAG_CONS` cell already has its `tail` (`cell[1]`) relocated by
            // `evacuate_cons_spine`, so scanning a cons cell only inspects `cell[0]` (`head`).
            while young_scan < to_top || old_scan < self.old_top {
                while young_scan < to_top {
                    let w0 = to_space[young_scan];
                    if !needs_minor_reloc(w0) && (w0.0 & TAG_MASK) != TAG_HEADER {
                        young_scan += 2;
                    } else if (w0.0 & TAG_MASK) != TAG_HEADER {
                        let head_idx = young_scan;
                        young_scan += 2;
                        let relocated_h = relocate_one(
                            w0,
                            from_young,
                            mature_limit,
                            &mut to_space,
                            &mut to_top,
                            &mut young_scan,
                            old_vec,
                            &mut self.old_top,
                            &mut old_scan,
                            overflow,
                            &mut ov_forward,
                            &mut stats,
                        );
                        to_space[head_idx] = relocated_h;
                    } else if (w0.0 & HDR_SUBTAG_MASK) == HDR_TUPLE {
                        let total_words = 1 + RawWord::header_payload(w0.0);
                        for off in 1..total_words {
                            let child = to_space[young_scan + off];
                            if needs_minor_reloc(child) {
                                to_space[young_scan + off] = relocate_one(
                                    child,
                                    from_young,
                                    mature_limit,
                                    &mut to_space,
                                    &mut to_top,
                                    &mut young_scan,
                                    old_vec,
                                    &mut self.old_top,
                                    &mut old_scan,
                                    overflow,
                                    &mut ov_forward,
                                    &mut stats,
                                );
                            }
                        }
                        young_scan += total_words;
                    } else {
                        let layout = decode_header_layout(w0.0)
                            .expect("valid heap header at object boundary in to_space");
                        if layout.marks_refc_bin {
                            let byte_len = RawWord::header_payload(w0.0);
                            let bin_id = to_space[young_scan + 1].0 as u32;
                            let charge = vheap_charge(self.bins.mark_young(bin_id, byte_len));
                            surviving_vheap_young = surviving_vheap_young.saturating_add(charge);
                        } else if track_cold
                            && let Some((slot, generation)) =
                                cold_handle_key(&to_space[young_scan..])
                        {
                            self.cold.mark_young(slot, generation);
                        }
                        for off in layout.traced_start..layout.traced_end {
                            let child = to_space[young_scan + off];
                            if needs_minor_reloc(child) {
                                to_space[young_scan + off] = relocate_one(
                                    child,
                                    from_young,
                                    mature_limit,
                                    &mut to_space,
                                    &mut to_top,
                                    &mut young_scan,
                                    old_vec,
                                    &mut self.old_top,
                                    &mut old_scan,
                                    overflow,
                                    &mut ov_forward,
                                    &mut stats,
                                );
                            }
                        }
                        young_scan += layout.total_words;
                    }
                }

                while old_scan < self.old_top {
                    let w0 = old_vec[old_scan];
                    if !needs_minor_reloc(w0) && (w0.0 & TAG_MASK) != TAG_HEADER {
                        old_scan += 2;
                    } else if (w0.0 & TAG_MASK) != TAG_HEADER {
                        let head_idx = old_scan;
                        old_scan += 2;
                        let relocated_h = relocate_one(
                            w0,
                            from_young,
                            mature_limit,
                            &mut to_space,
                            &mut to_top,
                            &mut young_scan,
                            old_vec,
                            &mut self.old_top,
                            &mut old_scan,
                            overflow,
                            &mut ov_forward,
                            &mut stats,
                        );
                        old_vec[head_idx] = relocated_h;
                    } else if (w0.0 & HDR_SUBTAG_MASK) == HDR_TUPLE {
                        let total_words = 1 + RawWord::header_payload(w0.0);
                        for off in 1..total_words {
                            let child = old_vec[old_scan + off];
                            if needs_minor_reloc(child) {
                                old_vec[old_scan + off] = relocate_one(
                                    child,
                                    from_young,
                                    mature_limit,
                                    &mut to_space,
                                    &mut to_top,
                                    &mut young_scan,
                                    old_vec,
                                    &mut self.old_top,
                                    &mut old_scan,
                                    overflow,
                                    &mut ov_forward,
                                    &mut stats,
                                );
                            }
                        }
                        old_scan += total_words;
                    } else {
                        let layout = decode_header_layout(w0.0)
                            .expect("valid heap header at object boundary in old_space");
                        if layout.marks_refc_bin {
                            let byte_len = RawWord::header_payload(w0.0);
                            let bin_id = old_vec[old_scan + 1].0 as u32;
                            self.bins.mark_promoted_old(bin_id);
                            self.bin_vheap_old =
                                self.bin_vheap_old.saturating_add(vheap_charge(byte_len));
                        } else if track_cold
                            && let Some((slot, generation)) = cold_handle_key(&old_vec[old_scan..])
                        {
                            self.cold.mark_promoted_old(slot, generation);
                        }
                        for off in layout.traced_start..layout.traced_end {
                            let child = old_vec[old_scan + off];
                            if needs_minor_reloc(child) {
                                old_vec[old_scan + off] = relocate_one(
                                    child,
                                    from_young,
                                    mature_limit,
                                    &mut to_space,
                                    &mut to_top,
                                    &mut young_scan,
                                    old_vec,
                                    &mut self.old_top,
                                    &mut old_scan,
                                    overflow,
                                    &mut ov_forward,
                                    &mut stats,
                                );
                            }
                        }
                        old_scan += layout.total_words;
                    }
                }
            }
        }

        // Phase 4: Off-heap binary and cold-handle sweep & semi-space flip.
        stats.swept_offheap_bins = self.bins.sweep_unmarked_young();
        stats.swept_cold_handles = self.cold.sweep_unmarked_young();
        stats.surviving_bin_vheap_young = surviving_vheap_young;

        self.bin_vheap_young = surviving_vheap_young;
        self.needs_gc = self.bin_vheap_young > self.bin_vheap_limit;
        self.note_collected_allocation(to_top, overflow);
        let target_len = young_words.max(to_top);
        if to_space.len() > target_len {
            to_space.truncate(target_len);
        }
        self.spare_young = core::mem::replace(&mut self.young, to_space);
        self.young_top = to_top;
        self.young_mature_limit = to_top;
        self.minor_gc_count = self.minor_gc_count.saturating_add(1);
        self.gc_count = self.gc_count.wrapping_add(1);

        stats
    }

    /// Full / Major Cheney collection (`erlang:garbage_collect/0`, `erlang:hibernate/3`).
    pub fn collect_full(
        &mut self,
        roots: &mut [RawWord],
        overflow: Option<&OverflowScratch>,
        shrink_to_live: bool,
    ) -> MinorGcStats {
        let young_words = self.young.len();
        self.collect_full_slices(&mut [roots], overflow, young_words, shrink_to_live)
    }

    /// In-place slice-root Full GC (`0` root `Vec` allocations).
    pub fn collect_full_slices(
        &mut self,
        root_slices: &mut [&mut [RawWord]],
        overflow: Option<&OverflowScratch>,
        young_words: usize,
        shrink_to_live: bool,
    ) -> MinorGcStats {
        self.collect_full_visit(overflow, young_words, shrink_to_live, |relocate| {
            for slice in root_slices.iter_mut() {
                for root in slice.iter_mut() {
                    relocate(root);
                }
            }
        })
    }

    /// Compacts all reachable data for `erlang:hibernate/3`, shrinking backing slabs to live size.
    pub fn collect_hibernate_visit(
        &mut self,
        overflow: Option<&OverflowScratch>,
        visit_roots: impl FnOnce(&mut dyn FnMut(&mut RawWord)),
    ) -> MinorGcStats {
        self.collect_full_visit(overflow, 0, true, visit_roots)
    }

    /// Visitor Full GC without root staging: evacuates all reachable `Young`, `Old`, and
    /// `OverflowScratch` objects into a single compacted `SPACE_YOUNG` buffer. The
    /// callback must visit every live root slot exactly once and must not unwind.
    /// On completion the collection itself recomputes the vheap accounting and
    /// resets `needs_gc` to `false`; callers that want survivor pressure to trigger
    /// another collection re-check via [`RegionOwner::should_trigger_minor_gc`].
    /// Fresh destination storage or overflow forwarders may still be allocated,
    /// so only the root staging claim is `0`.
    pub fn collect_full_visit(
        &mut self,
        overflow: Option<&OverflowScratch>,
        young_words: usize,
        shrink_to_live: bool,
        visit_roots: impl FnOnce(&mut dyn FnMut(&mut RawWord)),
    ) -> MinorGcStats {
        self.bins.reset_all_marks_for_full_gc();
        self.cold.reset_all_marks_for_full_gc();
        let track_cold = !self.cold.is_empty();

        let ov_words = overflow.map_or(0, |ov| ov.words.len());
        let mut to_space = if shrink_to_live {
            let cap = (self.young_top + self.old_top + ov_words).clamp(16, 64);
            let mut v: ProcWordVec = Vec::with_capacity_in(cap, OriginAlloc::new());
            v.resize(cap, RawWord(0));
            v
        } else {
            let mut v = core::mem::replace(
                &mut self.spare_young,
                Vec::new_in(OriginAlloc::<Processes>::new()),
            );
            let need = young_words.max(self.young_top + self.old_top + ov_words);
            v.resize(need, RawWord(0));
            v
        };
        let mut to_top: usize = 0;
        let mut scan: usize = 0;

        let mut ov_forward: ProcWordVec = match overflow {
            Some(ov) => alloc_zeroed_proc_vec(ov.words.len()),
            None => Vec::new_in(OriginAlloc::new()),
        };

        let mut stats = MinorGcStats::default();
        let mut surviving_vheap_young: usize = 0;

        {
            let from_young = &mut self.young[..self.young_top];
            let mut empty_old: [RawWord; 0] = [];
            let from_old: &mut [RawWord] = if self.old_top > 0 {
                let old_top = self.old_top;
                &mut self.old.make_owned_mut(old_top)[..old_top]
            } else {
                &mut empty_old
            };

            // Phase 1: Relocate root set in place (with iterative cons-spine evacuation).
            {
                let mut relocate_root = |root: &mut RawWord| {
                    *root = relocate_full_one(
                        *root,
                        from_young,
                        from_old,
                        &mut to_space,
                        &mut to_top,
                        &mut scan,
                        overflow,
                        &mut ov_forward,
                        &mut stats,
                    );
                };
                visit_roots(&mut relocate_root);
                if !self.group_leader.is_nil() {
                    relocate_root(&mut self.group_leader);
                }
                if let Some(dict) = self.process_dict.as_deref_mut() {
                    for (k, v) in dict.iter_mut() {
                        relocate_root(k);
                        relocate_root(v);
                    }
                }
            }

            // Phase 2: Single-pass Cheney transitive scan.
            while scan < to_top {
                let w0 = to_space[scan];
                if !needs_full_reloc(w0) && (w0.0 & TAG_MASK) != TAG_HEADER {
                    scan += 2;
                } else if (w0.0 & TAG_MASK) != TAG_HEADER {
                    let head_idx = scan;
                    scan += 2;
                    let relocated_h = relocate_full_one(
                        w0,
                        from_young,
                        from_old,
                        &mut to_space,
                        &mut to_top,
                        &mut scan,
                        overflow,
                        &mut ov_forward,
                        &mut stats,
                    );
                    to_space[head_idx] = relocated_h;
                } else if (w0.0 & HDR_SUBTAG_MASK) == HDR_TUPLE {
                    let total_words = 1 + RawWord::header_payload(w0.0);
                    for off in 1..total_words {
                        let child = to_space[scan + off];
                        if needs_full_reloc(child) {
                            to_space[scan + off] = relocate_full_one(
                                child,
                                from_young,
                                from_old,
                                &mut to_space,
                                &mut to_top,
                                &mut scan,
                                overflow,
                                &mut ov_forward,
                                &mut stats,
                            );
                        }
                    }
                    scan += total_words;
                } else {
                    let layout = decode_header_layout(w0.0)
                        .expect("valid heap header at object boundary in full GC to_space");
                    if layout.marks_refc_bin {
                        let byte_len = RawWord::header_payload(w0.0);
                        let bin_id = to_space[scan + 1].0 as u32;
                        let charge = vheap_charge(self.bins.mark_young(bin_id, byte_len));
                        surviving_vheap_young = surviving_vheap_young.saturating_add(charge);
                    } else if track_cold
                        && let Some((slot, generation)) = cold_handle_key(&to_space[scan..])
                    {
                        self.cold.mark_young(slot, generation);
                    }
                    for off in layout.traced_start..layout.traced_end {
                        let child = to_space[scan + off];
                        if needs_full_reloc(child) {
                            to_space[scan + off] = relocate_full_one(
                                child,
                                from_young,
                                from_old,
                                &mut to_space,
                                &mut to_top,
                                &mut scan,
                                overflow,
                                &mut ov_forward,
                                &mut stats,
                            );
                        }
                    }
                    scan += layout.total_words;
                }
            }
        }

        stats.swept_offheap_bins = self.bins.sweep_unmarked_young();
        stats.swept_cold_handles = self.cold.sweep_unmarked_young();
        stats.surviving_bin_vheap_young = surviving_vheap_young;

        self.note_collected_allocation(to_top, overflow);
        if shrink_to_live {
            to_space.resize(to_top, RawWord(0));
            to_space.shrink_to_fit();
            self.spare_young = Vec::new_in(OriginAlloc::new());
            self.young = to_space;
            self.old.reset_after_full_gc(true);
        } else {
            let target_len = young_words.max(to_top);
            if to_space.len() > target_len {
                to_space.truncate(target_len);
            }
            self.spare_young = core::mem::replace(&mut self.young, to_space);
            self.old.reset_after_full_gc(false);
        }

        self.young_top = to_top;
        self.young_mature_limit = to_top;
        self.old_top = 0;
        self.bin_vheap_young = surviving_vheap_young;
        self.bin_vheap_old = 0;
        self.needs_gc = false;
        self.minor_gc_count = 0;
        self.gc_count = self.gc_count.wrapping_add(1);
        stats
    }

    /// Compacts all live objects reachable from `visit_roots`, `group_leader`, and
    /// `process_dict` into a tight `SPACE_OLD` (`0b01`) slice with `young_top == 0`,
    /// verifying that **`0` `HDR_MATCH_CTX` words exist in the compacted slice** so
    /// inline Cranelift bitstring code never mutates `.rodata` `OldSpace::StaticBorrowed`!
    ///
    /// Returns the source index of any live match context before moving the heap or roots.
    /// The visitor must enumerate the same roots on every call.
    pub fn compact_into_old_for_snapshot(
        &mut self,
        mut visit_roots: impl FnMut(&mut dyn FnMut(&mut RawWord)),
    ) -> Result<(), usize> {
        if validate_no_match_ctx_in_old_slice(&self.young[..self.young_top]).is_err()
            || validate_no_match_ctx_in_old_slice(&self.old[..self.old_top]).is_err()
        {
            let mut roots = Vec::new();
            visit_roots(&mut |word| roots.push(*word));
            self.push_meta_roots(&mut roots);
            let mut seen = HashSet::new();
            while let Some(word) = roots.pop() {
                if !word.is_direct_ptr() || word.ptr_space() == SPACE_LITERAL || !seen.insert(word)
                {
                    continue;
                }
                let tail = region_object_tail(self, word);
                if word.tag() == TAG_CONS {
                    roots.extend_from_slice(&tail[..2]);
                } else {
                    let hdr = tail[0].0;
                    if hdr & HDR_SUBTAG_MASK == HDR_MATCH_CTX {
                        return Err(word.ptr_index());
                    }
                    let layout = decode_header_layout(hdr).expect("valid heap header");
                    roots.extend_from_slice(&tail[layout.traced_start..layout.traced_end]);
                }
            }
        }
        let _ = self.collect_full_visit(None, 0, true, &mut visit_roots);
        let to_top = self.young_top;
        debug_assert!(validate_no_match_ctx_in_old_slice(&self.young[..to_top]).is_ok());

        let rewrite_young_to_old = |w: &mut RawWord| {
            if w.is_direct_ptr() && w.ptr_space() == SPACE_YOUNG {
                *w = RawWord::direct(w.tag(), SPACE_OLD, w.ptr_index());
            }
        };

        let mut at = 0usize;
        while at < to_top {
            let w0 = self.young[at];
            if (w0.0 & TAG_MASK) != TAG_HEADER {
                if at + 1 < to_top {
                    rewrite_young_to_old(&mut self.young[at]);
                    rewrite_young_to_old(&mut self.young[at + 1]);
                }
                at += 2;
            } else {
                let layout =
                    decode_header_layout(w0.0).expect("valid header in compacted snapshot heap");
                for off in layout.traced_start..layout.traced_end {
                    if let Some(slot) = self.young.get_mut(at + off) {
                        rewrite_young_to_old(slot);
                    }
                }
                at += layout.total_words.max(1);
            }
        }

        visit_roots(&mut |root| rewrite_young_to_old(root));
        if !self.group_leader.is_nil() {
            rewrite_young_to_old(&mut self.group_leader);
        }
        if let Some(dict) = self.process_dict.as_deref_mut() {
            for (k, v) in dict.iter_mut() {
                rewrite_young_to_old(k);
                rewrite_young_to_old(v);
            }
        }

        for slot in &mut self.bins.slots {
            if slot.backing.is_some() {
                slot.in_old = true;
                slot.marked_young = false;
            }
        }
        self.cold.mark_all_in_old();

        let mut compacted = core::mem::replace(&mut self.young, alloc_zeroed_proc_vec(0));
        compacted.truncate(to_top);
        compacted.shrink_to_fit();
        self.old = OldSpace::Owned(compacted);
        self.old_top = to_top;
        self.young_top = 0;
        self.young_mature_limit = 0;
        self.bin_vheap_old = self.bin_vheap_young;
        self.bin_vheap_young = 0;
        self.needs_gc = false;
        self.minor_gc_count = 0;
        Ok(())
    }

    /// Copies a rooted term DAG into the receiver, preserving sharing. Matching literal
    /// snapshots can share objects outside releasing or reclaimed areas. Off-heap binaries
    /// share immutable backing when possible.
    ///
    /// The source term must be resident in its heap or literals. Absorb any overflow
    /// scratch before calling.
    pub fn copy_term_from(&mut self, sender: &mut RegionOwner, root: RawWord) -> RawWord {
        debug_assert!(root.as_overflow_ref().is_none());
        if !root.is_direct_ptr() {
            return root;
        }
        copy_resident_dag(self, sender, root)
    }
}

/// Whether `w` (a value word, never `TAG_HEADER`/`TAG_FORWARD`) requires relocation during
/// Minor GC: true only for `SPACE_YOUNG` (`0b00`) direct pointers and `TAG_OVERFLOW`.
#[inline(always)]
const fn needs_minor_reloc(w: RawWord) -> bool {
    let tag = w.0 & TAG_MASK;
    tag == dreamvm_core_word::TAG_OVERFLOW
        || (tag >= TAG_CONS && tag <= TAG_BOXED && (w.0 & 0x18) == 0)
}

/// Whether `w` requires relocation during Full GC: true for `SPACE_YOUNG` (`0b00`),
/// `SPACE_OLD` (`0b01`), and `TAG_OVERFLOW` (`SPACE_LITERAL = 0b10` and immediates stay as-is).
#[inline(always)]
const fn needs_full_reloc(w: RawWord) -> bool {
    let tag = w.0 & TAG_MASK;
    tag == dreamvm_core_word::TAG_OVERFLOW
        || (tag >= TAG_CONS && tag <= TAG_BOXED && (w.0 & 0x10) == 0)
}

/// Scalar boxed headers with zero traced child slots AND zero off-heap binary / cold-handle marks.
#[inline(always)]
const fn header_has_zero_gc_work(hdr: u64) -> bool {
    matches!(
        hdr & HDR_SUBTAG_MASK,
        HDR_FLOAT | HDR_BIG_INT | HDR_HEAP_BIN | HDR_LOCAL_REF | HDR_EXTERNAL_ID
    )
}

#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn relocate_one(
    word: RawWord,
    from_young: &mut [RawWord],
    mature_limit: usize,
    to_space: &mut ProcWordVec,
    to_top: &mut usize,
    young_scan: &mut usize,
    old_space: &mut ProcWordVec,
    old_top: &mut usize,
    old_scan: &mut usize,
    overflow: Option<&OverflowScratch>,
    ov_forward: &mut [RawWord],
    stats: &mut MinorGcStats,
) -> RawWord {
    if !needs_minor_reloc(word) {
        return word;
    }
    if (word.0 & 0x1F) == TAG_CONS {
        return evacuate_cons_spine(
            word,
            from_young,
            mature_limit,
            to_space,
            to_top,
            young_scan,
            old_space,
            old_top,
            old_scan,
            overflow,
            ov_forward,
            stats,
        );
    }
    relocate_non_young_cons(
        word,
        from_young,
        mature_limit,
        to_space,
        to_top,
        young_scan,
        old_space,
        old_top,
        old_scan,
        overflow,
        ov_forward,
        stats,
    )
}

/// Evacuates a `TAG_CONS` spine iteratively (`0` Rust call-stack recursion), following
/// unforwarded `SPACE_YOUNG` (and `OverflowScratch`) `TAG_CONS` tails linearly while
/// batching the `to_top`/`young_scan` cursor write-backs into locals and advancing
/// the Cheney scan immediately over non-relocating heads (`0` second-pass Cheney
/// scan for pure immediate/atom/PID/old/literal lists). Each fast-loop progression
/// still checks destination capacity before reserving the next two words.
#[inline]
#[allow(clippy::too_many_arguments)]
fn evacuate_cons_spine(
    start_word: RawWord,
    from_young: &mut [RawWord],
    mature_limit: usize,
    to_space: &mut ProcWordVec,
    to_top: &mut usize,
    young_scan: &mut usize,
    old_space: &mut ProcWordVec,
    old_top: &mut usize,
    old_scan: &mut usize,
    overflow: Option<&OverflowScratch>,
    ov_forward: &mut [RawWord],
    stats: &mut MinorGcStats,
) -> RawWord {
    let (mut head, mut tail, mut dst_space, mut dst_idx) = if (start_word.0 & 0x1F) == TAG_CONS {
        let cur_from = (start_word.0 >> 5) as usize;
        let Some(pair) = from_young
            .get_mut(cur_from..)
            .and_then(|s| s.first_chunk_mut::<2>())
        else {
            return start_word;
        };
        let w0 = pair[0];
        if (w0.0 & TAG_MASK) == TAG_FORWARD {
            return RawWord((w0.0 & !TAG_MASK) | TAG_CONS);
        }
        let t0 = pair[1];
        if cur_from >= mature_limit {
            let idx = *to_top;
            if idx + 2 > to_space.len() {
                ensure_proc_vec_space(to_space, idx, 64);
            }
            *to_top = idx + 2;
            pair[0] = RawWord::forward(SPACE_YOUNG, idx);
            stats.copied_young_words += 2;
            (w0, t0, SPACE_YOUNG, idx)
        } else {
            let idx = *old_top;
            if idx + 2 > old_space.len() {
                ensure_proc_vec_space(old_space, idx, 64);
            }
            *old_top = idx + 2;
            pair[0] = RawWord::forward(SPACE_OLD, idx);
            stats.promoted_old_words += 2;
            (w0, t0, SPACE_OLD, idx)
        }
    } else if let Some((_, ov_idx)) = start_word.as_overflow_ref() {
        cold_path();
        if let Some(&cached) = ov_forward.get(ov_idx)
            && cached.0 != 0
        {
            return cached;
        }
        let ov = overflow.expect("TAG_OVERFLOW word requires OverflowScratch");
        let Some(&[w0, t0]) = ov.words.get(ov_idx..).and_then(|s| s.first_chunk::<2>()) else {
            return start_word;
        };
        let idx = *to_top;
        if idx + 2 > to_space.len() {
            ensure_proc_vec_space(to_space, idx, 64);
        }
        *to_top = idx + 2;
        let materialized = RawWord::direct(TAG_CONS, SPACE_YOUNG, idx);
        if let Some(fwd_slot) = ov_forward.get_mut(ov_idx) {
            *fwd_slot = materialized;
        }
        stats.materialized_overflow_words += 2;
        (w0, t0, SPACE_YOUNG, idx)
    } else {
        return start_word;
    };

    let first_out = RawWord::direct(TAG_CONS, dst_space, dst_idx);
    let mut local_to_top = *to_top;
    let mut local_young_scan = *young_scan;
    let mut local_old_top = *old_top;
    let mut local_old_scan = *old_scan;
    let mut local_copied = 0usize;
    let mut local_promoted = 0usize;

    loop {
        // Hot fast loop for ephemeral young cons spines (`>= mature_limit`),
        // batching cursor writes into locals and reserving the next destination
        // pair with one capacity check per progression.
        if dst_space == SPACE_YOUNG && (tail.0 & 0x1F) == TAG_CONS {
            let to_slice = to_space.as_mut_slice();
            while (tail.0 & 0x1F) == TAG_CONS {
                let next_from = (tail.0 >> 5) as usize;
                if next_from < mature_limit || local_to_top + 2 > to_slice.len() {
                    break;
                }
                let Some(pair) = from_young
                    .get_mut(next_from..)
                    .and_then(|s| s.first_chunk_mut::<2>())
                else {
                    if let Some(dst_pair) = to_slice
                        .get_mut(dst_idx..)
                        .and_then(|s| s.first_chunk_mut::<2>())
                    {
                        *dst_pair = [head, tail];
                    }
                    if local_young_scan == dst_idx && !needs_minor_reloc(head) {
                        local_young_scan = dst_idx + 2;
                    }
                    *to_top = local_to_top;
                    *young_scan = local_young_scan;
                    *old_top = local_old_top;
                    *old_scan = local_old_scan;
                    stats.copied_young_words += local_copied;
                    stats.promoted_old_words += local_promoted;
                    return first_out;
                };
                let next_w0 = pair[0];
                if (next_w0.0 & TAG_MASK) == TAG_FORWARD {
                    let fwd_tail = RawWord((next_w0.0 & !TAG_MASK) | TAG_CONS);
                    if let Some(dst_pair) = to_slice
                        .get_mut(dst_idx..)
                        .and_then(|s| s.first_chunk_mut::<2>())
                    {
                        *dst_pair = [head, fwd_tail];
                    }
                    if local_young_scan == dst_idx && !needs_minor_reloc(head) {
                        local_young_scan = dst_idx + 2;
                    }
                    *to_top = local_to_top;
                    *young_scan = local_young_scan;
                    *old_top = local_old_top;
                    *old_scan = local_old_scan;
                    stats.copied_young_words += local_copied;
                    stats.promoted_old_words += local_promoted;
                    return first_out;
                }
                let next_tail = pair[1];
                let next_idx = local_to_top;
                local_to_top = next_idx + 2;
                local_copied += 2;
                pair[0] = RawWord::forward(SPACE_YOUNG, next_idx);
                let next_ptr = RawWord::direct(TAG_CONS, SPACE_YOUNG, next_idx);
                if let Some(dst_pair) = to_slice
                    .get_mut(dst_idx..)
                    .and_then(|s| s.first_chunk_mut::<2>())
                {
                    *dst_pair = [head, next_ptr];
                }
                if local_young_scan == dst_idx && !needs_minor_reloc(head) {
                    local_young_scan = dst_idx + 2;
                }
                head = next_w0;
                tail = next_tail;
                dst_idx = next_idx;
            }
        }

        if (tail.0 & 0x1F) == TAG_CONS {
            let next_from = (tail.0 >> 5) as usize;
            let Some(pair) = from_young
                .get_mut(next_from..)
                .and_then(|s| s.first_chunk_mut::<2>())
            else {
                write_cons_cell(
                    dst_space,
                    dst_idx,
                    head,
                    tail,
                    to_space,
                    &mut local_young_scan,
                    old_space,
                    &mut local_old_scan,
                );
                *to_top = local_to_top;
                *young_scan = local_young_scan;
                *old_top = local_old_top;
                *old_scan = local_old_scan;
                stats.copied_young_words += local_copied;
                stats.promoted_old_words += local_promoted;
                return first_out;
            };
            let next_w0 = pair[0];
            if (next_w0.0 & TAG_MASK) == TAG_FORWARD {
                let fwd_tail = RawWord((next_w0.0 & !TAG_MASK) | TAG_CONS);
                write_cons_cell(
                    dst_space,
                    dst_idx,
                    head,
                    fwd_tail,
                    to_space,
                    &mut local_young_scan,
                    old_space,
                    &mut local_old_scan,
                );
                *to_top = local_to_top;
                *young_scan = local_young_scan;
                *old_top = local_old_top;
                *old_scan = local_old_scan;
                stats.copied_young_words += local_copied;
                stats.promoted_old_words += local_promoted;
                return first_out;
            }
            let next_tail = pair[1];
            let (next_space, next_idx) = if next_from >= mature_limit {
                let idx = local_to_top;
                if idx + 2 > to_space.len() {
                    ensure_proc_vec_space(to_space, idx, 64);
                }
                local_to_top = idx + 2;
                pair[0] = RawWord::forward(SPACE_YOUNG, idx);
                local_copied += 2;
                (SPACE_YOUNG, idx)
            } else {
                let idx = local_old_top;
                if idx + 2 > old_space.len() {
                    ensure_proc_vec_space(old_space, idx, 64);
                }
                local_old_top = idx + 2;
                pair[0] = RawWord::forward(SPACE_OLD, idx);
                local_promoted += 2;
                (SPACE_OLD, idx)
            };
            let next_ptr = RawWord::direct(TAG_CONS, next_space, next_idx);
            write_cons_cell(
                dst_space,
                dst_idx,
                head,
                next_ptr,
                to_space,
                &mut local_young_scan,
                old_space,
                &mut local_old_scan,
            );
            head = next_w0;
            tail = next_tail;
            dst_space = next_space;
            dst_idx = next_idx;
            continue;
        }

        if !needs_minor_reloc(tail) {
            write_cons_cell(
                dst_space,
                dst_idx,
                head,
                tail,
                to_space,
                &mut local_young_scan,
                old_space,
                &mut local_old_scan,
            );
            *to_top = local_to_top;
            *young_scan = local_young_scan;
            *old_top = local_old_top;
            *old_scan = local_old_scan;
            stats.copied_young_words += local_copied;
            stats.promoted_old_words += local_promoted;
            return first_out;
        }

        if let Some((orig_tag, ov_idx)) = tail.as_overflow_ref() {
            cold_path();
            if orig_tag == TAG_CONS {
                if let Some(&cached) = ov_forward.get(ov_idx)
                    && cached.0 != 0
                {
                    write_cons_cell(
                        dst_space,
                        dst_idx,
                        head,
                        cached,
                        to_space,
                        &mut local_young_scan,
                        old_space,
                        &mut local_old_scan,
                    );
                    *to_top = local_to_top;
                    *young_scan = local_young_scan;
                    *old_top = local_old_top;
                    *old_scan = local_old_scan;
                    stats.copied_young_words += local_copied;
                    stats.promoted_old_words += local_promoted;
                    return first_out;
                }
                let ov = overflow.expect("TAG_OVERFLOW word requires OverflowScratch");
                let Some(&[next_w0, next_tail]) =
                    ov.words.get(ov_idx..).and_then(|s| s.first_chunk::<2>())
                else {
                    write_cons_cell(
                        dst_space,
                        dst_idx,
                        head,
                        tail,
                        to_space,
                        &mut local_young_scan,
                        old_space,
                        &mut local_old_scan,
                    );
                    *to_top = local_to_top;
                    *young_scan = local_young_scan;
                    *old_top = local_old_top;
                    *old_scan = local_old_scan;
                    stats.copied_young_words += local_copied;
                    stats.promoted_old_words += local_promoted;
                    return first_out;
                };
                let next_idx = local_to_top;
                if next_idx + 2 > to_space.len() {
                    ensure_proc_vec_space(to_space, next_idx, 64);
                }
                local_to_top = next_idx + 2;
                let next_ptr = RawWord::direct(TAG_CONS, SPACE_YOUNG, next_idx);
                if let Some(fwd_slot) = ov_forward.get_mut(ov_idx) {
                    *fwd_slot = next_ptr;
                }
                stats.materialized_overflow_words += 2;
                write_cons_cell(
                    dst_space,
                    dst_idx,
                    head,
                    next_ptr,
                    to_space,
                    &mut local_young_scan,
                    old_space,
                    &mut local_old_scan,
                );
                head = next_w0;
                tail = next_tail;
                dst_space = SPACE_YOUNG;
                dst_idx = next_idx;
                continue;
            }
        }

        *to_top = local_to_top;
        *young_scan = local_young_scan;
        *old_top = local_old_top;
        *old_scan = local_old_scan;
        stats.copied_young_words += local_copied;
        stats.promoted_old_words += local_promoted;
        let term_tail = relocate_non_cons_minor(
            tail,
            from_young,
            mature_limit,
            to_space,
            to_top,
            young_scan,
            old_space,
            old_top,
            old_scan,
            overflow,
            ov_forward,
            stats,
        );
        write_cons_cell(
            dst_space, dst_idx, head, term_tail, to_space, young_scan, old_space, old_scan,
        );
        return first_out;
    }
}

#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn write_cons_cell(
    dst_space: usize,
    dst_idx: usize,
    head: RawWord,
    relocated_tail: RawWord,
    to_space: &mut [RawWord],
    young_scan: &mut usize,
    old_space: &mut [RawWord],
    old_scan: &mut usize,
) {
    if dst_space == SPACE_YOUNG {
        if let Some(dst_pair) = to_space
            .get_mut(dst_idx..)
            .and_then(|s| s.first_chunk_mut::<2>())
        {
            *dst_pair = [head, relocated_tail];
        }
        if *young_scan == dst_idx && !needs_minor_reloc(head) {
            *young_scan = dst_idx + 2;
        }
    } else {
        if let Some(dst_pair) = old_space
            .get_mut(dst_idx..)
            .and_then(|s| s.first_chunk_mut::<2>())
        {
            *dst_pair = [head, relocated_tail];
        }
        if *old_scan == dst_idx && !needs_minor_reloc(head) {
            *old_scan = dst_idx + 2;
        }
    }
}

#[inline]
#[allow(clippy::too_many_arguments)]
fn relocate_non_young_cons(
    word: RawWord,
    from_young: &mut [RawWord],
    mature_limit: usize,
    to_space: &mut ProcWordVec,
    to_top: &mut usize,
    young_scan: &mut usize,
    old_space: &mut ProcWordVec,
    old_top: &mut usize,
    old_scan: &mut usize,
    overflow: Option<&OverflowScratch>,
    ov_forward: &mut [RawWord],
    stats: &mut MinorGcStats,
) -> RawWord {
    if let Some((orig_ptr_tag, _)) = word.as_overflow_ref() {
        cold_path();
        if orig_ptr_tag == TAG_CONS {
            return evacuate_cons_spine(
                word,
                from_young,
                mature_limit,
                to_space,
                to_top,
                young_scan,
                old_space,
                old_top,
                old_scan,
                overflow,
                ov_forward,
                stats,
            );
        }
    }
    relocate_non_cons_minor(
        word,
        from_young,
        mature_limit,
        to_space,
        to_top,
        young_scan,
        old_space,
        old_top,
        old_scan,
        overflow,
        ov_forward,
        stats,
    )
}

#[inline]
#[allow(clippy::too_many_arguments)]
fn relocate_non_cons_minor(
    word: RawWord,
    from_young: &mut [RawWord],
    mature_limit: usize,
    to_space: &mut ProcWordVec,
    to_top: &mut usize,
    young_scan: &mut usize,
    old_space: &mut ProcWordVec,
    old_top: &mut usize,
    old_scan: &mut usize,
    overflow: Option<&OverflowScratch>,
    ov_forward: &mut [RawWord],
    stats: &mut MinorGcStats,
) -> RawWord {
    if word.is_direct_ptr() {
        if word.ptr_space() != SPACE_YOUNG {
            return word;
        }
        let ptr_tag = word.tag();
        let from_idx = word.ptr_index();
        let Some(&w0) = from_young.get(from_idx) else {
            return word;
        };
        if (w0.0 & TAG_MASK) == TAG_FORWARD {
            return RawWord((w0.0 & !TAG_MASK) | ptr_tag);
        }
        let is_tuple = (w0.0 & HDR_SUBTAG_MASK) == HDR_TUPLE;
        let obj_len = if is_tuple {
            1 + RawWord::header_payload(w0.0)
        } else {
            decode_header_layout(w0.0)
                .expect("valid header in from_young")
                .total_words
        };
        if from_idx < mature_limit {
            let dst_idx = *old_top;
            if dst_idx + obj_len > old_space.len() {
                ensure_proc_vec_space(old_space, dst_idx, obj_len.max(64));
            }
            let dst_slice = &mut old_space[dst_idx..dst_idx + obj_len];
            dst_slice.copy_from_slice(&from_young[from_idx..from_idx + obj_len]);
            *old_top = dst_idx + obj_len;
            if *old_scan == dst_idx {
                let skip = if is_tuple {
                    dst_slice[1..].iter().all(|&e| !needs_minor_reloc(e))
                } else {
                    header_has_zero_gc_work(w0.0)
                };
                if skip {
                    *old_scan = dst_idx + obj_len;
                }
            }
            from_young[from_idx] = RawWord::forward(SPACE_OLD, dst_idx);
            stats.promoted_old_words += obj_len;
            RawWord::direct(ptr_tag, SPACE_OLD, dst_idx)
        } else {
            let dst_idx = *to_top;
            if dst_idx + obj_len > to_space.len() {
                ensure_proc_vec_space(to_space, dst_idx, obj_len.max(64));
            }
            let dst_slice = &mut to_space[dst_idx..dst_idx + obj_len];
            dst_slice.copy_from_slice(&from_young[from_idx..from_idx + obj_len]);
            *to_top = dst_idx + obj_len;
            if *young_scan == dst_idx {
                let skip = if is_tuple {
                    dst_slice[1..].iter().all(|&e| !needs_minor_reloc(e))
                } else {
                    header_has_zero_gc_work(w0.0)
                };
                if skip {
                    *young_scan = dst_idx + obj_len;
                }
            }
            from_young[from_idx] = RawWord::forward(SPACE_YOUNG, dst_idx);
            stats.copied_young_words += obj_len;
            RawWord::direct(ptr_tag, SPACE_YOUNG, dst_idx)
        }
    } else if let Some((orig_ptr_tag, ov_idx)) = word.as_overflow_ref() {
        cold_path();
        if let Some(&cached) = ov_forward.get(ov_idx)
            && cached.0 != 0
        {
            return cached;
        }
        let ov = overflow.expect("TAG_OVERFLOW word requires OverflowScratch");
        let Some(&w0) = ov.words.get(ov_idx) else {
            return word;
        };
        let is_tuple = (w0.0 & HDR_SUBTAG_MASK) == HDR_TUPLE;
        let obj_len = if is_tuple {
            1 + RawWord::header_payload(w0.0)
        } else {
            decode_header_layout(w0.0)
                .expect("valid header in OverflowScratch")
                .total_words
        };
        let dst_idx = *to_top;
        if dst_idx + obj_len > to_space.len() {
            ensure_proc_vec_space(to_space, dst_idx, obj_len.max(64));
        }
        let dst_slice = &mut to_space[dst_idx..dst_idx + obj_len];
        dst_slice.copy_from_slice(&ov.words[ov_idx..ov_idx + obj_len]);
        *to_top = dst_idx + obj_len;
        if *young_scan == dst_idx {
            let skip = if is_tuple {
                dst_slice[1..].iter().all(|&e| !needs_minor_reloc(e))
            } else {
                header_has_zero_gc_work(w0.0)
            };
            if skip {
                *young_scan = dst_idx + obj_len;
            }
        }
        let materialized = RawWord::direct(orig_ptr_tag, SPACE_YOUNG, dst_idx);
        if let Some(fwd_slot) = ov_forward.get_mut(ov_idx) {
            *fwd_slot = materialized;
        }
        stats.materialized_overflow_words += obj_len;
        materialized
    } else {
        word
    }
}

#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn relocate_full_one(
    word: RawWord,
    from_young: &mut [RawWord],
    from_old: &mut [RawWord],
    to_space: &mut ProcWordVec,
    to_top: &mut usize,
    scan: &mut usize,
    overflow: Option<&OverflowScratch>,
    ov_forward: &mut [RawWord],
    stats: &mut MinorGcStats,
) -> RawWord {
    if !needs_full_reloc(word) {
        return word;
    }
    if (word.0 & 0x17) == TAG_CONS {
        return evacuate_full_cons_spine(
            word, from_young, from_old, to_space, to_top, scan, overflow, ov_forward, stats,
        );
    }
    if let Some((orig_ptr_tag, _)) = word.as_overflow_ref() {
        cold_path();
        if orig_ptr_tag == TAG_CONS {
            return evacuate_full_cons_spine(
                word, from_young, from_old, to_space, to_top, scan, overflow, ov_forward, stats,
            );
        }
    }
    relocate_full_non_cons(
        word, from_young, from_old, to_space, to_top, scan, overflow, ov_forward, stats,
    )
}

#[inline]
#[allow(clippy::too_many_arguments)]
fn evacuate_full_cons_spine(
    start_word: RawWord,
    from_young: &mut [RawWord],
    from_old: &mut [RawWord],
    to_space: &mut ProcWordVec,
    to_top: &mut usize,
    scan: &mut usize,
    overflow: Option<&OverflowScratch>,
    ov_forward: &mut [RawWord],
    stats: &mut MinorGcStats,
) -> RawWord {
    let (mut head, mut tail, mut dst_idx) = if (start_word.0 & 0x17) == TAG_CONS {
        let src_slice: &mut [RawWord] = if start_word.ptr_space() == SPACE_YOUNG {
            from_young
        } else {
            from_old
        };
        let cur_from = (start_word.0 >> 5) as usize;
        let Some(pair) = src_slice
            .get_mut(cur_from..)
            .and_then(|s| s.first_chunk_mut::<2>())
        else {
            return start_word;
        };
        let w0 = pair[0];
        if (w0.0 & TAG_MASK) == TAG_FORWARD {
            return RawWord((w0.0 & !TAG_MASK) | TAG_CONS);
        }
        let t0 = pair[1];
        let idx = *to_top;
        if idx + 2 > to_space.len() {
            ensure_proc_vec_space(to_space, idx, 64);
        }
        *to_top = idx + 2;
        pair[0] = RawWord::forward(SPACE_YOUNG, idx);
        stats.copied_young_words += 2;
        (w0, t0, idx)
    } else if let Some((_, ov_idx)) = start_word.as_overflow_ref() {
        cold_path();
        if let Some(&cached) = ov_forward.get(ov_idx)
            && cached.0 != 0
        {
            return cached;
        }
        let ov = overflow.expect("TAG_OVERFLOW word requires OverflowScratch");
        let Some(&[w0, t0]) = ov.words.get(ov_idx..).and_then(|s| s.first_chunk::<2>()) else {
            return start_word;
        };
        let idx = *to_top;
        if idx + 2 > to_space.len() {
            ensure_proc_vec_space(to_space, idx, 64);
        }
        *to_top = idx + 2;
        let materialized = RawWord::direct(TAG_CONS, SPACE_YOUNG, idx);
        if let Some(fwd_slot) = ov_forward.get_mut(ov_idx) {
            *fwd_slot = materialized;
        }
        stats.materialized_overflow_words += 2;
        (w0, t0, idx)
    } else {
        return start_word;
    };

    let first_out = RawWord::direct(TAG_CONS, SPACE_YOUNG, dst_idx);
    let mut local_to_top = *to_top;
    let mut local_scan = *scan;
    let mut local_copied = 0usize;

    loop {
        if (tail.0 & 0x17) == TAG_CONS {
            let to_slice = to_space.as_mut_slice();
            while (tail.0 & 0x17) == TAG_CONS && local_to_top + 2 <= to_slice.len() {
                let src_slice: &mut [RawWord] = if tail.ptr_space() == SPACE_YOUNG {
                    from_young
                } else {
                    from_old
                };
                let next_from = (tail.0 >> 5) as usize;
                let Some(pair) = src_slice
                    .get_mut(next_from..)
                    .and_then(|s| s.first_chunk_mut::<2>())
                else {
                    if let Some(dst_pair) = to_slice
                        .get_mut(dst_idx..)
                        .and_then(|s| s.first_chunk_mut::<2>())
                    {
                        *dst_pair = [head, tail];
                    }
                    if local_scan == dst_idx && !needs_full_reloc(head) {
                        local_scan = dst_idx + 2;
                    }
                    *to_top = local_to_top;
                    *scan = local_scan;
                    stats.copied_young_words += local_copied;
                    return first_out;
                };
                let next_w0 = pair[0];
                if (next_w0.0 & TAG_MASK) == TAG_FORWARD {
                    let fwd_tail = RawWord((next_w0.0 & !TAG_MASK) | TAG_CONS);
                    if let Some(dst_pair) = to_slice
                        .get_mut(dst_idx..)
                        .and_then(|s| s.first_chunk_mut::<2>())
                    {
                        *dst_pair = [head, fwd_tail];
                    }
                    if local_scan == dst_idx && !needs_full_reloc(head) {
                        local_scan = dst_idx + 2;
                    }
                    *to_top = local_to_top;
                    *scan = local_scan;
                    stats.copied_young_words += local_copied;
                    return first_out;
                }
                let next_tail = pair[1];
                let next_idx = local_to_top;
                local_to_top = next_idx + 2;
                local_copied += 2;
                pair[0] = RawWord::forward(SPACE_YOUNG, next_idx);
                let next_ptr = RawWord::direct(TAG_CONS, SPACE_YOUNG, next_idx);
                if let Some(dst_pair) = to_slice
                    .get_mut(dst_idx..)
                    .and_then(|s| s.first_chunk_mut::<2>())
                {
                    *dst_pair = [head, next_ptr];
                }
                if local_scan == dst_idx && !needs_full_reloc(head) {
                    local_scan = dst_idx + 2;
                }
                head = next_w0;
                tail = next_tail;
                dst_idx = next_idx;
            }
        }

        if (tail.0 & 0x17) == TAG_CONS {
            let src_slice: &mut [RawWord] = if tail.ptr_space() == SPACE_YOUNG {
                from_young
            } else {
                from_old
            };
            let next_from = (tail.0 >> 5) as usize;
            let Some(pair) = src_slice
                .get_mut(next_from..)
                .and_then(|s| s.first_chunk_mut::<2>())
            else {
                write_full_cons_cell(dst_idx, head, tail, to_space, &mut local_scan);
                *to_top = local_to_top;
                *scan = local_scan;
                stats.copied_young_words += local_copied;
                return first_out;
            };
            let next_w0 = pair[0];
            if (next_w0.0 & TAG_MASK) == TAG_FORWARD {
                let fwd_tail = RawWord((next_w0.0 & !TAG_MASK) | TAG_CONS);
                write_full_cons_cell(dst_idx, head, fwd_tail, to_space, &mut local_scan);
                *to_top = local_to_top;
                *scan = local_scan;
                stats.copied_young_words += local_copied;
                return first_out;
            }
            let next_tail = pair[1];
            let next_idx = local_to_top;
            ensure_proc_vec_space(to_space, next_idx, 64);
            local_to_top = next_idx + 2;
            pair[0] = RawWord::forward(SPACE_YOUNG, next_idx);
            local_copied += 2;
            let next_ptr = RawWord::direct(TAG_CONS, SPACE_YOUNG, next_idx);
            write_full_cons_cell(dst_idx, head, next_ptr, to_space, &mut local_scan);
            head = next_w0;
            tail = next_tail;
            dst_idx = next_idx;
            continue;
        }

        if !needs_full_reloc(tail) {
            write_full_cons_cell(dst_idx, head, tail, to_space, &mut local_scan);
            *to_top = local_to_top;
            *scan = local_scan;
            stats.copied_young_words += local_copied;
            return first_out;
        }

        if let Some((orig_tag, ov_idx)) = tail.as_overflow_ref() {
            cold_path();
            if orig_tag == TAG_CONS {
                if let Some(&cached) = ov_forward.get(ov_idx)
                    && cached.0 != 0
                {
                    write_full_cons_cell(dst_idx, head, cached, to_space, &mut local_scan);
                    *to_top = local_to_top;
                    *scan = local_scan;
                    stats.copied_young_words += local_copied;
                    return first_out;
                }
                let ov = overflow.expect("TAG_OVERFLOW word requires OverflowScratch");
                let Some(&[next_w0, next_tail]) =
                    ov.words.get(ov_idx..).and_then(|s| s.first_chunk::<2>())
                else {
                    write_full_cons_cell(dst_idx, head, tail, to_space, &mut local_scan);
                    *to_top = local_to_top;
                    *scan = local_scan;
                    stats.copied_young_words += local_copied;
                    return first_out;
                };
                let next_idx = local_to_top;
                if next_idx + 2 > to_space.len() {
                    ensure_proc_vec_space(to_space, next_idx, 64);
                }
                local_to_top = next_idx + 2;
                let next_ptr = RawWord::direct(TAG_CONS, SPACE_YOUNG, next_idx);
                if let Some(fwd_slot) = ov_forward.get_mut(ov_idx) {
                    *fwd_slot = next_ptr;
                }
                stats.materialized_overflow_words += 2;
                write_full_cons_cell(dst_idx, head, next_ptr, to_space, &mut local_scan);
                head = next_w0;
                tail = next_tail;
                dst_idx = next_idx;
                continue;
            }
        }

        *to_top = local_to_top;
        *scan = local_scan;
        stats.copied_young_words += local_copied;
        let term_tail = relocate_full_non_cons(
            tail, from_young, from_old, to_space, to_top, scan, overflow, ov_forward, stats,
        );
        write_full_cons_cell(dst_idx, head, term_tail, to_space, scan);
        return first_out;
    }
}

#[inline(always)]
fn write_full_cons_cell(
    dst_idx: usize,
    head: RawWord,
    relocated_tail: RawWord,
    to_space: &mut [RawWord],
    scan: &mut usize,
) {
    if let Some(dst_pair) = to_space
        .get_mut(dst_idx..)
        .and_then(|s| s.first_chunk_mut::<2>())
    {
        *dst_pair = [head, relocated_tail];
    }
    if *scan == dst_idx && !needs_full_reloc(head) {
        *scan = dst_idx + 2;
    }
}

#[inline]
#[allow(clippy::too_many_arguments)]
fn relocate_full_non_cons(
    word: RawWord,
    from_young: &mut [RawWord],
    from_old: &mut [RawWord],
    to_space: &mut ProcWordVec,
    to_top: &mut usize,
    scan: &mut usize,
    overflow: Option<&OverflowScratch>,
    ov_forward: &mut [RawWord],
    stats: &mut MinorGcStats,
) -> RawWord {
    if word.is_direct_ptr() {
        let ptr_tag = word.tag();
        let src_slice: &mut [RawWord] = match word.ptr_space() {
            SPACE_YOUNG => from_young,
            SPACE_OLD => from_old,
            _ => return word,
        };
        let from_idx = word.ptr_index();
        let Some(&w0) = src_slice.get(from_idx) else {
            return word;
        };
        if (w0.0 & TAG_MASK) == TAG_FORWARD {
            return RawWord((w0.0 & !TAG_MASK) | ptr_tag);
        }
        let is_tuple = (w0.0 & HDR_SUBTAG_MASK) == HDR_TUPLE;
        let obj_len = if is_tuple {
            1 + RawWord::header_payload(w0.0)
        } else {
            decode_header_layout(w0.0)
                .expect("valid header in full GC source")
                .total_words
        };
        let dst_idx = *to_top;
        if dst_idx + obj_len > to_space.len() {
            ensure_proc_vec_space(to_space, dst_idx, obj_len.max(64));
        }
        let dst_slice = &mut to_space[dst_idx..dst_idx + obj_len];
        dst_slice.copy_from_slice(&src_slice[from_idx..from_idx + obj_len]);
        *to_top = dst_idx + obj_len;
        if *scan == dst_idx {
            let skip = if is_tuple {
                dst_slice[1..].iter().all(|&e| !needs_full_reloc(e))
            } else {
                header_has_zero_gc_work(w0.0)
            };
            if skip {
                *scan = dst_idx + obj_len;
            }
        }
        src_slice[from_idx] = RawWord::forward(SPACE_YOUNG, dst_idx);
        stats.copied_young_words += obj_len;
        RawWord::direct(ptr_tag, SPACE_YOUNG, dst_idx)
    } else if let Some((orig_ptr_tag, ov_idx)) = word.as_overflow_ref() {
        cold_path();
        if let Some(&cached) = ov_forward.get(ov_idx)
            && cached.0 != 0
        {
            return cached;
        }
        let ov = overflow.expect("TAG_OVERFLOW word requires OverflowScratch");
        let Some(&w0) = ov.words.get(ov_idx) else {
            return word;
        };
        let is_tuple = (w0.0 & HDR_SUBTAG_MASK) == HDR_TUPLE;
        let obj_len = if is_tuple {
            1 + RawWord::header_payload(w0.0)
        } else {
            decode_header_layout(w0.0)
                .expect("valid header in OverflowScratch")
                .total_words
        };
        let dst_idx = *to_top;
        if dst_idx + obj_len > to_space.len() {
            ensure_proc_vec_space(to_space, dst_idx, obj_len.max(64));
        }
        let dst_slice = &mut to_space[dst_idx..dst_idx + obj_len];
        dst_slice.copy_from_slice(&ov.words[ov_idx..ov_idx + obj_len]);
        *to_top = dst_idx + obj_len;
        if *scan == dst_idx {
            let skip = if is_tuple {
                dst_slice[1..].iter().all(|&e| !needs_full_reloc(e))
            } else {
                header_has_zero_gc_work(w0.0)
            };
            if skip {
                *scan = dst_idx + obj_len;
            }
        }
        let materialized = RawWord::direct(orig_ptr_tag, SPACE_YOUNG, dst_idx);
        if let Some(fwd_slot) = ov_forward.get_mut(ov_idx) {
            *fwd_slot = materialized;
        }
        stats.materialized_overflow_words += obj_len;
        materialized
    } else {
        word
    }
}

/// Grows `buf` so that writing `add` words at `top` fits, doubling with a minimum.
/// Callers pass proven extents: `top + add` must not overflow `usize`
/// (debug-asserted; any out-of-bounds write still fails Rust's bounds checks).
#[inline(always)]
pub fn ensure_proc_vec_space(buf: &mut ProcWordVec, top: usize, add: usize) {
    debug_assert!(add <= usize::MAX - top, "proc vec extent overflow");
    let needed = top + add;
    if needed > buf.len() {
        cold_path();
        let new_cap = (buf.len().saturating_mul(2)).max(needed).max(32);
        buf.resize(new_cap, RawWord(0));
    }
}

fn copy_resident_dag(dst: &mut RegionOwner, src: &mut RegionOwner, root: RawWord) -> RawWord {
    let share_literals = src.lit.ptr_eq(&dst.lit);
    let mut memo = HashMap::new();
    let mut pending = Vec::new();
    let mut current = Some((root, None));
    let mut result = root;
    while let Some((word, field)) = current {
        debug_assert!(word.as_overflow_ref().is_none());
        let copy = if !word.is_direct_ptr() {
            word
        } else if let Some(&copy) = memo.get(&word) {
            copy
        } else if word.ptr_space() == SPACE_LITERAL
            && share_literals
            && (!src.lit.needs_release_check()
                || src
                    .lit
                    .release_hazards()
                    .is_none_or(|h| !h.must_copy(word.ptr_index())))
        {
            word
        } else {
            let tail = region_object_tail(src, word);
            let layout = if word.tag() == TAG_CONS {
                HeaderLayout {
                    total_words: 2,
                    traced_start: 0,
                    traced_end: 2,
                    marks_refc_bin: false,
                }
            } else {
                decode_header_layout(tail[0].0).expect("valid source heap header")
            };
            let at = dst.alloc_young(layout.total_words);
            dst.young[at..at + layout.total_words].copy_from_slice(&tail[..layout.total_words]);
            if layout.marks_refc_bin {
                let byte_len = RawWord::header_payload(tail[0].0);
                let bin_id = tail[1].0 as u32;
                let shared = src
                    .bins
                    .freeze_to_shared(bin_id, byte_len)
                    .expect("valid source off-heap binary");
                dst.young[at + 1] = RawWord(dst.bins.alloc_shared_arc(shared) as u64);
                dst.note_refc_bin_young(byte_len);
            } else if word.tag() != TAG_CONS
                && layout.total_words == 2
                && let Some((slot, generation)) = cold_handle_key(tail)
            {
                for_each_cold_carrier(&src.lit, &src.cold, word, slot, generation, |cold| {
                    dst.cold.insert_clone(cold);
                });
            }
            for offset in (layout.traced_start..layout.traced_end).rev() {
                let child = dst.young[at + offset];
                if child.is_direct_ptr() {
                    pending.push((child, Some(at + offset)));
                } else {
                    debug_assert!(child.as_overflow_ref().is_none());
                }
            }
            let copy = RawWord::direct(word.tag(), SPACE_YOUNG, at);
            memo.insert(word, copy);
            copy
        };
        if let Some(field) = field {
            dst.young[field] = copy;
        } else {
            result = copy;
        }
        current = pending.pop();
    }
    result
}

fn region_object_tail(src: &RegionOwner, ptr: RawWord) -> &[RawWord] {
    let idx = ptr.ptr_index();
    match ptr.ptr_space() {
        SPACE_YOUNG => &src.young[idx..src.young_top],
        SPACE_OLD => &src.old[idx..src.old_top],
        SPACE_LITERAL => &src.lit[idx..],
        _ => unreachable!(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dreamvm_core_word::{ATOM_OK, TAG_OVERFLOW};
    use std::collections::HashSet;
    use std::rc::Rc;

    #[test]
    fn vheap_limit_grows_above_three_quarters_and_halves_below_one_quarter() {
        assert_eq!(next_vheap_size(80, 100, 0), 4196);
        assert_eq!(next_vheap_size(50, 100, 0), 100);
        assert_eq!(next_vheap_size(10, 100, 0), 50);
        assert_eq!(next_vheap_size(10, 100, 80), 80);
        // Between the thresholds near the top of the range: no change.
        assert_eq!(
            next_vheap_size(usize::MAX / 3, usize::MAX / 2, 0),
            usize::MAX / 2
        );
    }

    #[test]
    fn turn_read_reports_the_immediate_empty_tuple_as_arity_zero() {
        let mut owner = RegionOwner::with_capacity(16, 0);
        let (pair, _) = owner
            .with_heap_mut(|heap| heap.alloc_tuple2(RawWord::small(1), RawWord::small(2)))
            .unwrap();
        owner
            .with_turn_read(pair, |read, w| {
                assert_eq!(read.tuple_arity(w), Some(2));
                let empty = read.brand(RawWord::EMPTY_TUPLE);
                assert_eq!(read.tuple_arity(empty), Some(0));
                assert_eq!(read.tuple_element_1based(empty, 1), None);
                assert_eq!(read.tuple_arity(read.brand(RawWord::NIL)), None);
            })
            .unwrap();
    }

    #[test]
    fn deferred_old_writes_stay_inside_the_live_old_span() {
        let mut owner = RegionOwner::with_capacity(16, 0);
        let mut words: ProcWordVec = Vec::new_in(OriginAlloc::new());
        words.resize(4, RawWord::small(0));
        owner.old = OldSpace::Owned(words);
        owner.old_top = 2;
        owner.apply_old_writes(&[(1, RawWord::small(7)), (3, RawWord::small(9))]);
        assert_eq!(
            &owner.old[..],
            &[
                RawWord::small(0),
                RawWord::small(7),
                RawWord::small(0),
                RawWord::small(0)
            ]
        );
    }

    #[test]
    fn overflow_lists_link_cells_in_order_and_end_in_their_tail() {
        let mut scratch = OverflowScratch::with_capacity(0);
        assert_eq!(
            scratch.alloc_byte_list_with_tail(&[], RawWord::small(5)),
            RawWord::small(5)
        );
        assert_eq!(scratch.alloc_word_list(&[]), RawWord::NIL);
        let bytes = scratch.alloc_byte_list_with_tail(&[1, 2], RawWord::small(5));
        let words = scratch.alloc_word_list(&[RawWord::small(8)]);
        assert_eq!(bytes, RawWord::overflow_ref(TAG_CONS, 0));
        assert_eq!(words, RawWord::overflow_ref(TAG_CONS, 4));
        assert_eq!(
            &scratch.words[..],
            &[
                RawWord::small(1),
                RawWord::overflow_ref(TAG_CONS, 2),
                RawWord::small(2),
                RawWord::small(5),
                RawWord::small(8),
                RawWord::NIL,
            ]
        );
    }

    #[test]
    fn promoting_shared_binary_wrappers_preserves_virtual_heap_charge() {
        use crate::binary::{alloc_init_writable_raw, bs_append_bytes_raw};

        let mut heap = RegionOwner::with_capacity(32, 32);
        let (mut roots, _) = heap
            .with_heap_mut(|heap| {
                let empty = alloc_init_writable_raw(heap, 128);
                let prefix = bs_append_bytes_raw(heap, empty, &[1; 40]).unwrap();
                [prefix, RawWord::NIL]
            })
            .unwrap();
        heap.collect_minor(&mut roots, None);
        assert_eq!(heap.bin_vheap_young, 40);
        roots[1] = heap
            .with_heap_mut(|heap| bs_append_bytes_raw(heap, roots[0], &[2; 60]).unwrap())
            .unwrap()
            .0;
        assert_eq!(heap.bin_vheap_young, 100);
        heap.collect_minor(&mut roots, None);
        assert_eq!((heap.bin_vheap_young, heap.bin_vheap_old), (100, 40));
        heap.collect_minor(&mut roots, None);
        assert_eq!(heap.bin_vheap_young, 0);
        assert_eq!(heap.bin_vheap_old, 140);

        heap.compact_into_old_for_snapshot(|visit| roots.iter_mut().for_each(visit))
            .unwrap();
        let restored = RegionOwner::from_snapshot_old_space(32, heap.old, heap.lit);
        assert_eq!(restored.bin_vheap_old, 140);
    }

    #[test]
    fn snapshot_refusal_leaves_live_roots_and_heap_in_place() {
        let mut heap = RegionOwner::with_capacity(32, 32);
        let (mut root, _) = heap
            .with_heap_mut(|heap| {
                heap.alloc_tuple2(RawWord::NIL, RawWord::NIL);
                let bin = crate::binary::alloc_binary_raw(heap, b"data");
                let context = crate::bs_match::bs_start_match_raw(heap, bin).unwrap();
                heap.alloc_cons(context, RawWord::NIL)
            })
            .unwrap();
        let before = (root, heap.young_used(), heap.gc_count);
        assert!(
            heap.compact_into_old_for_snapshot(|visit| visit(&mut root))
                .is_err()
        );
        assert_eq!((root, heap.young_used(), heap.gc_count), before);
        root = RawWord::NIL;
        assert!(
            heap.compact_into_old_for_snapshot(|visit| visit(&mut root))
                .is_ok()
        );
    }

    #[test]
    fn direct_copy_handles_deep_shared_terms_on_a_small_stack() {
        std::thread::Builder::new()
            .stack_size(128 * 1024)
            .spawn(|| {
                let mut src = RegionOwner::with_capacity(20_003, 0);
                let mut dst = RegionOwner::with_capacity(0, 0);
                let mut list = RawWord::NIL;
                for _ in 0..10_000 {
                    list = src.try_alloc_cons(RawWord::small(1), list).unwrap();
                }
                let pair = src.try_alloc_tuple2(list, list).unwrap();
                let copy = dst.copy_term_from(&mut src, pair);
                let fields = &dst.young[copy.ptr_index() + 1..copy.ptr_index() + 3];
                assert_eq!(fields[0], fields[1]);
                assert_eq!(dst.young_used(), src.young_used());
            })
            .unwrap()
            .join()
            .unwrap();
    }

    #[test]
    fn direct_copy_retains_the_custody_of_a_releasing_literal() {
        use crate::cold_resources::{SharedColdResourceTable, cold_handle_header};

        let table = SharedColdResourceTable::new();
        let cold = table.alloc_resource(42u64);
        let id = cold.id();
        let pool = LiteralPool::new();
        let block = pool.insert(2, Arc::from([cold]), |_, words| {
            words.copy_from_slice(&[
                cold_handle_header(id.kind, id.generation),
                RawWord(id.slot_idx as u64),
            ]);
        });
        let mut src = RegionOwner::with_capacity(0, 0);
        let mut dst = RegionOwner::with_capacity(0, 0);
        src.set_literals(pool.covering(block.version));
        dst.set_literals(src.lit.clone());
        let root = RawWord::direct(TAG_BOXED, SPACE_LITERAL, block.base);
        assert_eq!(dst.copy_term_from(&mut src, root), root);
        pool.retire(block.base);
        assert!(pool.switch_area());
        // Both heaps have run since the switch: their snapshot leaves the area's
        // carriers to the pool, which the copy reads them from.
        src.refresh_literals(&pool);
        dst.set_literals(src.lit.clone());
        let copied = dst.copy_term_from(&mut src, root);
        assert_eq!(copied.ptr_space(), SPACE_YOUNG);
        assert!(!pool.switch_area());
        src.set_literals(pool.snapshot());
        dst.set_literals(pool.snapshot());
        assert!(table.is_live(id));
        dst.collect_full(&mut [], None, false);
        assert!(!table.is_live(id));
    }

    #[test]
    fn gc_cost_is_positive_monotonic_and_bounded() {
        assert_eq!(gc_cost(0, 0), 1);
        assert!(gc_cost(100, 0) >= 1);
        assert!(gc_cost(10_000, 0) > gc_cost(100, 0));
        assert_eq!(gc_cost(usize::MAX, usize::MAX), i32::MAX as u32);
    }

    #[test]
    fn physical_allocated_words_and_lazy_spare_young() {
        let mut owner = RegionOwner::with_capacity(64, 0);
        // Lazy `spare_young` allocates 0 bytes until the first collection.
        assert_eq!(owner.spare_young.capacity(), 0);
        let a = owner
            .try_alloc_tuple2(RawWord::small(1), RawWord::small(2))
            .unwrap();
        let before = owner.allocated_words();
        assert_eq!(before, 0);
        let b = owner
            .try_alloc_cons(RawWord::small(3), RawWord::nil())
            .unwrap();
        assert_eq!(owner.allocated_words(), 2);
        let mut roots = [a, b];
        owner.collect_minor(&mut roots, None);
        assert_eq!(owner.young_top, 5);
        assert_eq!(owner.young_mature_limit, 5);
        assert_eq!(owner.allocated_words(), 2);
        let c = owner
            .try_alloc_tuple2(RawWord::small(4), RawWord::small(5))
            .unwrap();
        assert_eq!(owner.allocated_words(), 5);
        let mut roots2 = [roots[0], roots[1], c];
        owner.collect_minor(&mut roots2, None);
        assert_eq!(owner.old_top, 5);
        assert_eq!(owner.young_top, 3);
        assert_eq!(owner.allocated_words(), 5);
        owner.collect_full(&mut roots2, None, false);
        assert_eq!(owner.old_top, 0);
        assert_eq!(owner.young_top, 8);
        assert_eq!(owner.allocated_words(), 5);
    }

    #[test]
    fn drop_guard_transactional_young_rolls_back_on_none_and_commits_on_some() {
        let mut owner = RegionOwner::with_capacity(5, 8);
        // First tuple2 takes 3 words (`0..3`), second tuple2 needs 3 words (`3..6` > 5) -> None!
        let failed = owner.try_transactional_young(|o| {
            let t1 = o.try_alloc_tuple2(RawWord::small(1), RawWord::small(2))?;
            let t2 = o.try_alloc_tuple2(t1, RawWord::small(3))?;
            Some(t2)
        });
        assert!(failed.is_none());
        // `DropGuard` restored `young_top` back to 0!
        assert_eq!(owner.young_used(), 0);

        let committed = owner
            .try_transactional_young(|o| {
                let c1 = o.try_alloc_cons(RawWord::small(10), RawWord::nil())?;
                let t1 = o.try_alloc_tuple2(RawWord::atom(ATOM_OK), c1)?;
                Some(t1)
            })
            .unwrap();
        assert_eq!(owner.young_used(), 5);
        owner
            .with_turn_read(committed, |read, root| {
                assert_eq!(
                    read.tuple_element_1based(root, 1).unwrap().as_atom(),
                    Some(ATOM_OK)
                );
            })
            .unwrap();
    }

    #[test]
    fn minor_gc_relocates_mixed_young_overflow_dag_and_tracks_bin_vheap() {
        let mut owner = RegionOwner::with_capacity(8, 16);
        owner.bin_vheap_limit = 128;

        let young_tuple = owner
            .try_alloc_tuple2(RawWord::small(10), RawWord::small(20))
            .unwrap();
        let young_elem = owner
            .try_alloc_tuple2(RawWord::small(30), RawWord::small(40))
            .unwrap();
        let _dead_garbage = owner
            .try_alloc_cons(RawWord::small(999), RawWord::small(888))
            .unwrap();
        assert_eq!(owner.young_used(), 8);

        let mut ov = OverflowScratch::with_capacity(32);
        let _dead_bin_id = owner.bins.alloc_shared_bytes(&[0xEE; 100]);
        owner.note_refc_bin_young(100);
        let live_payload: Vec<u8> = (0u8..96).map(|i| i.wrapping_mul(7) ^ 0x5A).collect();
        let live_bin_id = owner.bins.alloc_shared_bytes(&live_payload);
        owner.note_refc_bin_young(live_payload.len());
        // Total `bin_vheap_young` = 196 >= 128 -> `needs_gc` triggered!
        assert!(owner.needs_gc);

        let spilled_bin = ov.alloc_refc_bin(live_payload.len(), live_bin_id);
        let spilled_cons = ov.alloc_cons(RawWord::small(50), RawWord::small(60));
        let mixed_pair = ov.alloc_tuple2(young_elem, spilled_cons);
        let diamond = ov.alloc_tuple2(young_tuple, young_tuple);
        let l3 = ov.alloc_cons(diamond, RawWord::nil());
        let l2 = ov.alloc_cons(mixed_pair, l3);
        let l1 = ov.alloc_cons(spilled_bin, l2);
        let list = ov.alloc_cons(young_tuple, l1);
        let ok_root = ov.alloc_tuple2(RawWord::atom(ATOM_OK), list);
        assert_eq!(ok_root.tag(), TAG_OVERFLOW);

        let mut roots = [ok_root];
        let stats = owner.collect_minor(&mut roots, Some(&ov));
        assert_eq!(stats.copied_young_words, 6);
        assert_eq!(stats.swept_offheap_bins, 1);
        assert_eq!(stats.surviving_bin_vheap_young, 96);
        assert_eq!(owner.bin_vheap_young, 96);
        assert!(!owner.needs_gc);
        assert_eq!(owner.offheap_bin_count(), 1);

        owner
            .with_turn_read(roots[0], |read, root| {
                let list = read.tuple_element_1based(root, 2).unwrap();
                let (e0, rest0) = read.as_cons(list).unwrap();
                let (_e1, rest1) = read.as_cons(rest0).unwrap();
                let (_e2, rest2) = read.as_cons(rest1).unwrap();
                let (e3, rest3) = read.as_cons(rest2).unwrap();
                assert!(rest3.raw().is_nil());
                let d1 = read.tuple_element_1based(e3, 1).unwrap();
                let d2 = read.tuple_element_1based(e3, 2).unwrap();
                assert_eq!(d1.raw(), e0.raw());
                assert_eq!(d2.raw(), e0.raw());
            })
            .unwrap();

        // Second Minor GC promotes mature survivors + `bin_vheap` to `Old`!
        let stats2 = owner.collect_minor(&mut roots, None);
        assert!(stats2.promoted_old_words > 0);
        assert_eq!(roots[0].ptr_space(), SPACE_OLD);
        assert_eq!(owner.bin_vheap_young, 0);
        assert_eq!(owner.bin_vheap_old, 96);
    }

    #[derive(Clone, Debug, PartialEq, Eq)]
    enum ModelTerm {
        Small(i64),
        Atom(u32),
        Nil,
        Cons(Rc<ModelTerm>, Rc<ModelTerm>),
        Tuple2(Rc<ModelTerm>, Rc<ModelTerm>),
    }

    fn verify_model<'turn>(
        read: &TurnRead<'_, 'turn>,
        word: BrandWord<'turn>,
        expected: &Rc<ModelTerm>,
        visited: &mut HashSet<(usize, u64)>,
    ) {
        let model_ptr = Rc::as_ptr(expected) as usize;
        if !visited.insert((model_ptr, word.raw().0)) {
            return;
        }
        match expected.as_ref() {
            ModelTerm::Small(v) => assert_eq!(word.as_small(), Some(*v)),
            ModelTerm::Atom(a) => assert_eq!(word.as_atom(), Some(*a)),
            ModelTerm::Nil => assert!(word.raw().is_nil()),
            ModelTerm::Cons(h, t) => {
                let (wh, wt) = read.as_cons(word).unwrap();
                verify_model(read, wh, h, visited);
                verify_model(read, wt, t, visited);
            }
            ModelTerm::Tuple2(a, b) => {
                let wa = read.tuple_element_1based(word, 1).unwrap();
                let wb = read.tuple_element_1based(word, 2).unwrap();
                if Rc::ptr_eq(a, b) {
                    assert_eq!(wa.raw(), wb.raw());
                }
                verify_model(read, wa, a, visited);
                verify_model(read, wb, b, visited);
            }
        }
    }

    #[test]
    fn randomized_200_round_mixed_young_overflow_dag_and_tenuring_stress() {
        let mut rng: u64 = 0xDEAD_BEEF_CAFE_1234;
        let mut next_u64 = || -> u64 {
            rng = rng.wrapping_add(0x9E37_79B9_7F4A_7C15);
            let mut z = rng;
            z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
            z ^ (z >> 31)
        };

        let mut owner = RegionOwner::with_capacity(12, 32);
        let mut live_roots: Vec<(RawWord, Rc<ModelTerm>)> = vec![
            (RawWord::nil(), Rc::new(ModelTerm::Nil)),
            (RawWord::atom(ATOM_OK), Rc::new(ModelTerm::Atom(ATOM_OK))),
        ];

        for round in 0..200 {
            let idx_a = (next_u64() as usize) % live_roots.len();
            let idx_b = (next_u64() as usize) % live_roots.len();
            let (mut cur_raw, mut cur_model) = live_roots[idx_a].clone();
            let (other_raw, other_model) = live_roots[idx_b].clone();
            let mut ov: Option<OverflowScratch> = None;

            for s in 0..(4 + ((next_u64() as usize) % 5)) {
                match (next_u64().wrapping_add(s as u64)) % 3 {
                    0 => {
                        let v = (round as i64) * 100 + (s as i64);
                        let w_small = RawWord::small(v);
                        cur_raw = owner.try_alloc_cons(w_small, cur_raw).unwrap_or_else(|| {
                            ov.get_or_insert_with(|| OverflowScratch::with_capacity(16))
                                .alloc_cons(w_small, cur_raw)
                        });
                        cur_model =
                            Rc::new(ModelTerm::Cons(Rc::new(ModelTerm::Small(v)), cur_model));
                    }
                    1 => {
                        cur_raw = owner.try_alloc_tuple2(cur_raw, cur_raw).unwrap_or_else(|| {
                            ov.get_or_insert_with(|| OverflowScratch::with_capacity(16))
                                .alloc_tuple2(cur_raw, cur_raw)
                        });
                        cur_model = Rc::new(ModelTerm::Tuple2(cur_model.clone(), cur_model));
                    }
                    _ => {
                        cur_raw = owner
                            .try_alloc_tuple2(cur_raw, other_raw)
                            .unwrap_or_else(|| {
                                ov.get_or_insert_with(|| OverflowScratch::with_capacity(16))
                                    .alloc_tuple2(cur_raw, other_raw)
                            });
                        cur_model = Rc::new(ModelTerm::Tuple2(cur_model, other_model.clone()));
                    }
                }
            }

            live_roots.push((cur_raw, cur_model));
            if live_roots.len() > 6 {
                live_roots.swap_remove(2);
            }

            if ov.is_some() || round % 3 == 0 {
                let mut raw_vec: Vec<RawWord> = live_roots.iter().map(|(w, _)| *w).collect();
                owner.collect_minor(&mut raw_vec, ov.as_ref());
                for ((slot, _), relocated) in live_roots.iter_mut().zip(raw_vec) {
                    *slot = relocated;
                }
                for (raw, model) in &live_roots {
                    owner
                        .with_turn_read(*raw, |read, branded| {
                            let mut visited = HashSet::new();
                            verify_model(read, branded, model, &mut visited);
                        })
                        .unwrap();
                }
            }
        }
        assert!(owner.minor_gc_count >= 60);
    }

    #[test]
    fn cons_spine_evacuation_100k_list_shared_suffixes_improper_and_promotion() {
        // (a) 100,000-element proper cons list (`0` stack overflow across Minor and Full GC).
        const N: usize = 100_000;
        let mut big = RegionOwner::with_capacity(2 * N + 64, 0);
        // Build `[0, 1, ..., N - 1]`, then allocate one dead cons cell afterwards.
        let mut list = RawWord::nil();
        for i in (0..N).rev() {
            list = big.try_alloc_cons(RawWord::small(i as i64), list).unwrap();
        }
        let _dead = big.try_alloc_cons(RawWord::small(-1), RawWord::nil());
        let mut roots = [list];
        let stats1 = big.collect_minor(&mut roots, None);
        assert_eq!(stats1.copied_young_words, 2 * N);
        assert_eq!(big.young_used(), 2 * N);

        // Verify order iteratively (`0` recursion).
        let mut cur = roots[0];
        for i in 0..N {
            assert_eq!(cur.tag(), TAG_CONS);
            assert_eq!(cur.ptr_space(), SPACE_YOUNG);
            let idx = cur.ptr_index();
            assert_eq!(big.young[idx], RawWord::small(i as i64));
            cur = big.young[idx + 1];
        }
        assert!(cur.is_nil());

        // Second Minor GC promotes all 100,000 cells to `Old`, and Full GC compacts back to `Young`.
        let stats2 = big.collect_minor(&mut roots, None);
        assert_eq!(stats2.promoted_old_words, 2 * N);
        assert_eq!(roots[0].ptr_space(), SPACE_OLD);
        let stats_full = big.collect_full(&mut roots, None, false);
        assert_eq!(stats_full.copied_young_words, 2 * N);
        assert_eq!(roots[0].ptr_space(), SPACE_YOUNG);

        // (b) Shared common suffixes (`L1 = [1, 2 | Shared]`, `L2 = [3, 4 | Shared]`)
        //     + head sharing into a later cell of the same spine (`SelfSpine = [Shared | [5 | Shared]]`).
        let mut dag = RegionOwner::with_capacity(128, 128);
        let s2 = dag
            .try_alloc_cons(RawWord::small(200), RawWord::nil())
            .unwrap();
        let shared = dag.try_alloc_cons(RawWord::small(100), s2).unwrap();
        let l1_b = dag.try_alloc_cons(RawWord::small(2), shared).unwrap();
        let l1 = dag.try_alloc_cons(RawWord::small(1), l1_b).unwrap();
        let l2_b = dag.try_alloc_cons(RawWord::small(4), shared).unwrap();
        let l2 = dag.try_alloc_cons(RawWord::small(3), l2_b).unwrap();
        let self_inner = dag.try_alloc_cons(RawWord::small(5), shared).unwrap();
        let self_spine = dag.try_alloc_cons(shared, self_inner).unwrap();

        let mut dag_roots = [l1, l2, self_spine];
        let dag_stats = dag.collect_minor(&mut dag_roots, None);
        // Unique cells: `s2`, `shared`, `l1_b`, `l1`, `l2_b`, `l2`, `self_inner`, `self_spine` = 8 cells = 16 words!
        assert_eq!(dag_stats.copied_young_words, 16);
        dag.with_turn_read(dag_roots[0], |read, _| {
            let (_, r1_1) = read.as_cons(read.brand(dag_roots[0])).unwrap();
            let (_, r1_shared) = read.as_cons(r1_1).unwrap();
            let (_, r2_1) = read.as_cons(read.brand(dag_roots[1])).unwrap();
            let (_, r2_shared) = read.as_cons(r2_1).unwrap();
            // Exact physical pointer identity preserved across shared suffix!
            assert_eq!(r1_shared.raw(), r2_shared.raw());

            let (ss_head, ss_tail) = read.as_cons(read.brand(dag_roots[2])).unwrap();
            let (_, ss_shared) = read.as_cons(ss_tail).unwrap();
            assert_eq!(ss_head.raw(), r1_shared.raw());
            assert_eq!(ss_shared.raw(), r1_shared.raw());
        })
        .unwrap();

        // (c) Improper lists (`[a | b]` immediate tail and `[a, b | {x, y}]` tuple tail)
        // & (d) Mixed `Young` -> `Old` promotion watermarks across a single cons spine!
        let mut mixed = RegionOwner::with_capacity(64, 64);
        let mature_tail_tuple = mixed
            .try_alloc_tuple2(RawWord::small(77), RawWord::small(88))
            .unwrap();
        let mature_improper = mixed
            .try_alloc_cons(RawWord::small(20), mature_tail_tuple)
            .unwrap();
        let mature_imm_improper = mixed
            .try_alloc_cons(RawWord::atom(ATOM_OK), RawWord::small(99))
            .unwrap();
        let mut m_roots = [mature_improper, mature_imm_improper];
        // Minor GC #1 marks `mature_improper`, `mature_tail_tuple`, and `mature_imm_improper` mature.
        mixed.collect_minor(&mut m_roots, None);
        assert!(mixed.young_mature_limit > 0);

        // Prepend fresh young cells (`>= young_mature_limit`) onto the mature tail!
        let fresh_b = mixed
            .try_alloc_cons(RawWord::small(11), m_roots[0])
            .unwrap();
        let fresh_a = mixed.try_alloc_cons(RawWord::small(10), fresh_b).unwrap();
        let mut m_roots2 = [fresh_a, m_roots[1]];
        // Minor GC #2 promotes the mature suffix (`2 + 3 + 2 = 7` words) to `Old` while keeping
        // the 2 fresh prefix cells (`4` words) in `Young`, linked seamlessly across spaces!
        let m_stats2 = mixed.collect_minor(&mut m_roots2, None);
        assert_eq!(m_stats2.copied_young_words, 4);
        assert_eq!(m_stats2.promoted_old_words, 7);
        assert_eq!(m_roots2[0].ptr_space(), SPACE_YOUNG);
        assert_eq!(m_roots2[1].ptr_space(), SPACE_OLD);

        mixed
            .with_turn_read(m_roots2[0], |read, root| {
                let (e0, t0) = read.as_cons(root).unwrap();
                assert_eq!(e0.as_small(), Some(10));
                assert_eq!(t0.raw().ptr_space(), SPACE_YOUNG);
                let (e1, t1) = read.as_cons(t0).unwrap();
                assert_eq!(e1.as_small(), Some(11));
                assert_eq!(t1.raw().ptr_space(), SPACE_OLD);
                let (e2, tup) = read.as_cons(t1).unwrap();
                assert_eq!(e2.as_small(), Some(20));
                assert_eq!(tup.raw().ptr_space(), SPACE_OLD);
                assert_eq!(
                    read.tuple_element_1based(tup, 1).unwrap().as_small(),
                    Some(77)
                );
                assert_eq!(
                    read.tuple_element_1based(tup, 2).unwrap().as_small(),
                    Some(88)
                );

                let (ih, it) = read.as_cons(read.brand(m_roots2[1])).unwrap();
                assert_eq!(ih.as_atom(), Some(ATOM_OK));
                assert_eq!(it.as_small(), Some(99));
            })
            .unwrap();
    }

    #[test]
    fn immediate_vs_boxed_tuples_and_direct_byte_list_gc_invariants() {
        use crate::cold_resources::{SharedColdResourceTable, alloc_cold_handle_in_heap};

        let shared_cold = SharedColdResourceTable::new();
        let cold_ref = shared_cold.alloc_resource(42_u64);

        let mut owner = RegionOwner::with_capacity(256, 64);
        let payload = b"direct-young-byte-list-payload";
        let (mut roots, ov) = owner
            .with_heap_mut(|heap| {
                let top_before = heap.young_top;
                let byte_list = heap.alloc_byte_list(payload);
                assert_eq!(heap.young_top, top_before + 2 * payload.len());
                assert!(heap.overflow.is_none());
                // Forward contiguous layout: cell `i` sits at `top_before + 2 * i`.
                for (i, &b) in payload.iter().enumerate() {
                    let cell_idx = top_before + 2 * i;
                    assert_eq!(heap.young[cell_idx], RawWord::small(i64::from(b)));
                    let expected_tail = if i + 1 < payload.len() {
                        RawWord::direct(TAG_CONS, SPACE_YOUNG, cell_idx + 2)
                    } else {
                        RawWord::NIL
                    };
                    assert_eq!(heap.young[cell_idx + 1], expected_tail);
                }

                // Immediate-only tuple (`{ok, 123, Pid}`) vs boxed tuple (`{RefcBin, ColdHandle, SharedImmTuple}`).
                let pid = RawWord::local_pid(0, 1, 7);
                let shared_imm_tup =
                    heap.alloc_tuple(&[RawWord::atom(ATOM_OK), RawWord::small(123), pid]);
                let big_bytes = vec![0xAB_u8; 128];
                let bin_id = heap.bins.alloc_shared_bytes(&big_bytes);
                heap.bin_vheap_young += vheap_charge(big_bytes.len());
                let refc_bin = {
                    let t = heap.young_top;
                    heap.young[t] = RawWord::refc_bin_header(big_bytes.len());
                    heap.young[t + 1] = RawWord(u64::from(bin_id));
                    heap.young_top = t + 2;
                    RawWord::direct(TAG_BOXED, SPACE_YOUNG, t)
                };
                let cold_w = alloc_cold_handle_in_heap(heap, &cold_ref);
                let boxed_tup = heap.alloc_tuple(&[refc_bin, cold_w, shared_imm_tup]);
                let pair_sharing = heap.alloc_tuple2(shared_imm_tup, boxed_tup);
                [byte_list, shared_imm_tup, pair_sharing]
            })
            .unwrap();
        assert!(ov.is_none());
        drop(cold_ref);
        assert_eq!(shared_cold.live_count(), 1);

        // Minor GC #1: evacuates forward byte list (`60` words), shared immediate tuple (`4` words,
        // evacuated once despite 3 references!), `pair_sharing` (`3` words), `boxed_tup` (`4` words),
        // `refc_bin` (`2` words), and `cold_w` (`2` words) = 75 words, keeping `RefcBin` and `ColdRef` alive!
        let st1 = owner.collect_minor(&mut roots, None);
        assert_eq!(
            st1.copied_young_words,
            2 * payload.len() + 4 + 3 + 4 + 2 + 2
        );
        assert_eq!(st1.swept_offheap_bins, 0);
        assert_eq!(st1.swept_cold_handles, 0);
        assert_eq!(shared_cold.live_count(), 1);

        // Verify DAG sharing on `shared_imm_tup` preserved across evacuation.
        owner
            .with_turn_read(roots[2], |read, pair| {
                let first = read.tuple_element_1based(pair, 1).unwrap().raw();
                let boxed = read.tuple_element_1based(pair, 2).unwrap();
                let nested_shared = read.tuple_element_1based(boxed, 3).unwrap().raw();
                assert_eq!(first, roots[1]);
                assert_eq!(nested_shared, roots[1]);
            })
            .unwrap();

        // Minor GC #2 promotes all mature objects to `SPACE_OLD`, keeping `RefcBin` and `ColdRef` in old.
        let st2 = owner.collect_minor(&mut roots, None);
        assert_eq!(st2.promoted_old_words, st1.copied_young_words);
        assert_eq!(shared_cold.live_count(), 1);

        // Tight-young `OverflowScratch` fallback on `alloc_byte_list` + `alloc_tuple`:
        let mut tight = RegionOwner::with_capacity(2, 16);
        let (mut t_roots, t_ov) = tight
            .with_heap_mut(|heap| {
                let spilled_bytes = heap.alloc_byte_list(b"overflow-bytes");
                let spilled_imm_tup =
                    heap.alloc_tuple(&[RawWord::atom(ATOM_OK), RawWord::small(999)]);
                [spilled_bytes, spilled_imm_tup]
            })
            .unwrap();
        assert!(t_ov.is_some());
        let st_ov = tight.collect_minor(&mut t_roots, t_ov.as_ref());
        assert_eq!(
            st_ov.materialized_overflow_words,
            2 * b"overflow-bytes".len() + 3
        );
        tight
            .with_turn_read(t_roots[0], |read, mut cur| {
                for &b in b"overflow-bytes" {
                    let (h, tl) = read.as_cons(cur).unwrap();
                    assert_eq!(h.as_small(), Some(i64::from(b)));
                    cur = tl;
                }
                assert!(cur.raw().is_nil());
            })
            .unwrap();

        // Full GC with empty roots sweeps `RefcBin` and retires `shared_cold` once `owner` clears roots.
        let st_clear = owner.collect_full(&mut [], None, true);
        assert_eq!(st_clear.copied_young_words, 0);
        assert_eq!(shared_cold.live_count(), 0);
        let _ = shared_cold.drain_finalizers();

        // Verify 64 KiB direct-Young byte list + 16,384 `{ok, Int}` tuples minor GC evacuation.
        let bench_bytes = vec![b'x'; 65_536];
        let mut bench_heap = RegionOwner::with_capacity(262_144, 64);
        let (mut b_roots, _) = bench_heap
            .with_heap_mut(|heap| {
                let bl = heap.alloc_byte_list(&bench_bytes);
                let mut tlist = RawWord::NIL;
                for i in 0..16_384_i64 {
                    let tup = heap.alloc_tuple2(RawWord::atom(ATOM_OK), RawWord::small(i));
                    tlist = heap.alloc_cons(tup, tlist);
                }
                [bl, tlist]
            })
            .unwrap();
        let b_stats = bench_heap.collect_minor(&mut b_roots, None);
        assert_eq!(b_stats.copied_young_words, 2 * 65_536 + 5 * 16_384);
    }

    #[test]
    fn random_dag_cons_and_tuple_span_gc_property() {
        let mut rng: u64 = 0xD1EA_5EED_2026_0002;
        let mut next_u64 = || {
            rng ^= rng << 13;
            rng ^= rng >> 7;
            rng ^= rng << 17;
            rng
        };

        for round in 0..40_usize {
            let mut owner = RegionOwner::with_capacity(64, 32);
            let mut nodes: Vec<RawWord> = Vec::with_capacity(80);
            nodes.push(RawWord::NIL);
            nodes.push(RawWord::atom(ATOM_OK));
            nodes.push(RawWord::small(round as i64));

            for step in 0..64_usize {
                if step == 24 {
                    let _ = owner.collect_minor(&mut nodes, None);
                }
                let kind = next_u64() % 4;
                let pick_a = nodes[(next_u64() as usize) % nodes.len()];
                let pick_b = nodes[(next_u64() as usize) % nodes.len()];
                let pick_c = nodes[(next_u64() as usize) % nodes.len()];
                let (built, ov) = owner
                    .with_heap_mut(|heap| match kind {
                        0 => heap.alloc_cons(RawWord::small((step as i64) * 3), pick_a),
                        1 => heap.alloc_cons(pick_a, pick_b),
                        2 => heap.alloc_tuple(&[
                            RawWord::atom(ATOM_OK),
                            RawWord::small(step as i64),
                            RawWord::local_pid(0, 1, step as u32),
                        ]),
                        _ => heap.alloc_tuple(&[pick_a, pick_b, pick_c]),
                    })
                    .unwrap();
                if let Some(ov_ref) = ov.as_ref() {
                    let mut all = nodes.clone();
                    all.push(built);
                    let _ = owner.collect_minor(&mut all, Some(ov_ref));
                    let new_built = all.pop().unwrap();
                    nodes = all;
                    nodes.push(new_built);
                } else {
                    nodes.push(built);
                }
            }

            // Capture structural equality against a `copy_term_from` clone before & after Minor + Full GC.
            let root = *nodes.last().unwrap();
            let mut oracle = RegionOwner::with_capacity(512, 64);
            let oracle_root = oracle.copy_term_from(&mut owner, root);

            let mut gc_roots = [root];
            let _ = owner.collect_minor(&mut gc_roots, None);
            let _ = owner.collect_minor(&mut gc_roots, None);
            let _ = owner.collect_full(&mut gc_roots, None, false);

            let mut check = RegionOwner::with_capacity(512, 64);
            let a = check.copy_term_from(&mut owner, gc_roots[0]);
            let b = check.copy_term_from(&mut oracle, oracle_root);
            let cmp = check
                .with_turn_read(a, |read, _| {
                    crate::compare::beam_cmp(*read, None, a, b, true)
                })
                .unwrap();
            assert_eq!(
                cmp,
                core::cmp::Ordering::Equal,
                "GC corrupted random DAG on round {round}"
            );
        }
    }

    #[test]
    fn alloc_tuple_empty_returns_canonical_empty_tuple_on_young_and_overflow() {
        let mut owner = RegionOwner::with_capacity(4, 0);
        let ((young_empty, overflow_empty), _) = owner
            .with_heap_mut(|heap| {
                let young_empty = heap.alloc_tuple(&[]);
                let overflow_empty = heap.overflow_mut().alloc_tuple(&[]);
                (young_empty, overflow_empty)
            })
            .unwrap();
        assert_eq!(young_empty, RawWord::EMPTY_TUPLE);
        assert_eq!(overflow_empty, RawWord::EMPTY_TUPLE);
        assert_eq!(owner.young_used(), 0);
        owner
            .with_turn_read(young_empty, |read, _| {
                assert!(crate::compare::beam_eq_exact(
                    *read,
                    None,
                    young_empty,
                    RawWord::EMPTY_TUPLE
                ));
                assert!(crate::compare::beam_eq_exact(
                    *read,
                    None,
                    overflow_empty,
                    RawWord::EMPTY_TUPLE
                ));
            })
            .unwrap();
    }

    #[test]
    fn with_literal_view_restores_overflow_old_writes_and_lit_upgrade_on_unwind() {
        let mut owner = RegionOwner::with_capacity(2, 4);
        owner.old_top = 2;
        let pool = LiteralPool::new();
        let older_snap = pool.snapshot();
        let _ = pool.insert(1, Arc::from([]), |_base, dst| {
            dst[0] = RawWord::small(42);
        });
        let newer_snap = pool.publish();
        let _ = pool.insert(1, Arc::from([]), |_base, dst| {
            dst[0] = RawWord::small(43);
        });
        let newest_snap = pool.publish();

        let mut panic_seen = false;
        let _ = owner.with_heap_mut(|heap| {
            // Seed overflow, deferred old_writes, and lit_upgrade before entering with_literal_view.
            let spilled = heap
                .overflow_mut()
                .alloc_cons(RawWord::small(1), RawWord::NIL);
            heap.write_old_word(0, RawWord::small(99));
            heap.request_literals(&older_snap);

            let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                heap.with_literal_view(&newer_snap, |view| {
                    view.request_literals(&newest_snap);
                    view.note_refc_bin_young(100);
                    let _ = view.alloc_cons(RawWord::small(2), RawWord::NIL);
                    panic!("simulated unwind");
                });
            }));
            panic_seen = res.is_err();
            assert!(
                heap.has_overflow(),
                "pre-existing overflow must survive unwind"
            );
            assert_eq!(
                heap.object_tail(spilled, TAG_CONS).map(|c| c[0]),
                Some(RawWord::small(1))
            );
            assert_eq!(heap.read_old_word(0), Some(RawWord::small(99)));
            assert_eq!(
                heap.lit_upgrade.as_ref().map(LiteralSnapshot::version),
                Some(newest_snap.version())
            );
            assert_eq!(heap.bin_vheap_young, 100);
            assert_eq!(heap.young_top, 2);
        });
        assert!(panic_seen);
        assert_eq!(owner.lit.version(), newest_snap.version());
    }

    #[test]
    fn rewind_young_releases_temporary_binary_and_cold_custody_including_reused_slots() {
        const { assert!(core::mem::size_of::<BinSlot>() <= 40) };

        let mut owner = RegionOwner::with_capacity(256, 64);
        let cold_table = crate::cold_resources::SharedColdResourceTable::new();
        let pre_handle = cold_table.alloc_resource(1u32);
        let outer_handle = cold_table.alloc_resource(2u32);
        let inner_handle = cold_table.alloc_resource(3u32);

        // Pre-populate three binary slots and one rooted cold handle, then GC two binaries away
        // to populate a multi-entry `free_head` chain.
        let ((keep_bin, keep_cold), _) = owner
            .with_heap_mut(|heap| {
                let keep = crate::binary::alloc_binary_raw(heap, &[1u8; 100]);
                let _dead1 = crate::binary::alloc_binary_raw(heap, &[2u8; 100]);
                let _dead2 = crate::binary::alloc_binary_raw(heap, &[3u8; 100]);
                let keep_cold = crate::cold_resources::alloc_cold_handle_in_heap(heap, &pre_handle);
                (keep, keep_cold)
            })
            .unwrap();
        let mut roots = [keep_bin, keep_cold];
        let _ = owner.collect_minor(&mut roots, None);
        assert_eq!(owner.offheap_bin_count(), 1);
        assert_eq!(owner.cold.len(), 1);
        assert_eq!(cold_table.live_count(), 3);

        // Outer rollback scope reuses one free-list slot and acquires one cold handle.
        let outer_mark = owner.young_mark();
        let (outer_reused, _) = owner
            .with_heap_mut(|heap| {
                let b = crate::binary::alloc_binary_raw(heap, &[4u8; 120]);
                heap.cold.insert_clone(&outer_handle);
                b
            })
            .unwrap();
        assert_eq!(owner.offheap_bin_count(), 2);
        assert_eq!(owner.cold.len(), 2);

        // Inner nested rollback scope reuses the remaining free-list slot, pushes a fresh tail
        // slot past `mark_len`, and acquires a second temporary cold handle.
        let inner_mark = owner.young_mark();
        let _ = owner
            .with_heap_mut(|heap| {
                let _reused2 = crate::binary::alloc_binary_raw(heap, &[5u8; 120]);
                let _pushed = crate::binary::alloc_binary_raw(heap, &[6u8; 120]);
                heap.cold.insert_clone(&inner_handle);
            })
            .unwrap();
        assert_eq!(owner.offheap_bin_count(), 4);
        assert_eq!(owner.cold.len(), 3);

        // Rewinding the inner scope drops only the inner reused + pushed slots and inner cold
        // handle, leaving the outer reused slot and outer cold handle live and readable.
        assert!(owner.rewind_young(inner_mark));
        assert_eq!(owner.offheap_bin_count(), 2);
        assert_eq!(owner.cold.len(), 2);
        assert!(
            owner
                .cold
                .contains(outer_handle.id().slot_idx, outer_handle.id().generation)
        );
        assert!(
            !owner
                .cold
                .contains(inner_handle.id().slot_idx, inner_handle.id().generation)
        );
        drop(inner_handle);
        assert_eq!(cold_table.live_count(), 2);
        owner
            .with_turn_read(outer_reused, |read, bw| {
                assert_eq!(
                    crate::binary::read_binary(read, bw).unwrap().as_slice(),
                    &[4u8; 120]
                );
            })
            .unwrap();

        // Rewinding the outer scope drops the outer reused slot and outer cold handle, restoring
        // the original free list while keeping pre-existing binary and cold custody intact.
        assert!(owner.rewind_young(outer_mark));
        assert_eq!(owner.offheap_bin_count(), 1);
        assert_eq!(owner.cold.len(), 1);
        assert!(
            owner
                .cold
                .contains(pre_handle.id().slot_idx, pre_handle.id().generation)
        );
        assert!(
            !owner
                .cold
                .contains(outer_handle.id().slot_idx, outer_handle.id().generation)
        );
        drop(outer_handle);
        assert_eq!(cold_table.live_count(), 1);

        // Pre-existing binary payload remains readable, and subsequent allocations reuse the
        // restored free-list slots cleanly without growing `slots`.
        owner
            .with_turn_read(roots[0], |read, bw| {
                assert_eq!(
                    crate::binary::read_binary(read, bw).unwrap().as_slice(),
                    &[1u8; 100]
                );
            })
            .unwrap();
        let slots_len_before = owner.bins.slots.len();
        let _ = owner
            .with_heap_mut(|heap| {
                let _a = crate::binary::alloc_binary_raw(heap, &[7u8; 120]);
                let _b = crate::binary::alloc_binary_raw(heap, &[8u8; 120]);
            })
            .unwrap();
        assert_eq!(owner.bins.slots.len(), slots_len_before);
        assert_eq!(owner.offheap_bin_count(), 3);
    }

    #[test]
    fn heap_checkpoint_rewind_restores_a_populated_heap_exactly() {
        let mut owner = RegionOwner::with_capacity(256, 64);
        let cold_table = crate::cold_resources::SharedColdResourceTable::new();
        let kept_handle = cold_table.alloc_resource(1u32);
        let temp_handle = cold_table.alloc_resource(2u32);

        // A populated destination: one binary, one cold handle, and some pressure.
        let (kept_bin, _) = owner
            .with_heap_mut(|heap| {
                heap.cold.insert_clone(&kept_handle);
                crate::binary::alloc_binary_raw(heap, &[1u8; 100])
            })
            .unwrap();
        let slots = owner.bins.slots.len();
        let bins = owner.offheap_bin_count();
        let pressure = owner.bin_vheap_young;
        let top = owner.young_top;
        assert_eq!((owner.cold.len(), bins), (1, 1));

        let (_, overflow) = owner
            .with_heap_mut(|heap| {
                let checkpoint = heap.checkpoint();
                let _ = crate::binary::alloc_binary_raw(heap, &[2u8; 100]);
                heap.cold.insert_clone(&temp_handle);
                let _ = heap.overflow_mut().alloc_float(1.5);
                heap.note_refc_bin_young(heap.bin_vheap_limit.saturating_mul(16) + 1024);
                assert!(heap.needs_gc);
                heap.rewind(checkpoint);
                assert!(!heap.needs_gc);
                assert_eq!(heap.bin_vheap_young, pressure);
                assert_eq!(heap.young_top, top);
                assert!(!heap.has_overflow());
            })
            .unwrap();
        assert!(overflow.is_none());
        assert_eq!(owner.bins.slots.len(), slots);
        assert_eq!(owner.offheap_bin_count(), bins);
        assert_eq!(owner.cold.len(), 1);
        drop(temp_handle);
        assert_eq!(cold_table.live_count(), 1);
        owner
            .with_turn_read(kept_bin, |read, bw| {
                assert_eq!(
                    crate::binary::read_binary(read, bw).unwrap().as_slice(),
                    &[1u8; 100]
                );
            })
            .unwrap();
    }

    #[test]
    fn tracked_bin_box_tracks_verified_utf8_spans_and_char_boundaries() {
        // "né ça" = [0x6e, 0xc3, 0xa9, 0x20, 0xc3, 0xa7, 0x61] (len 7)
        // char boundaries: 0, 1, 3, 4, 6, 7. Continuation bytes at 2 and 5.
        let bin = TrackedBinBox::from_shared_slice("né ça".as_bytes().into());
        assert!(!bin.has_verified_utf8(&(0..7)));
        assert!(bin.has_verified_utf8(&(3..3))); // empty range is trivially UTF-8
        assert!(!bin.has_verified_utf8(&(0..8))); // out of bounds

        // Verify suffix [4..7] ("ça"), then overlapping/adjacent prefix [0..4] ("né ").
        bin.mark_verified_utf8(4..7);
        assert!(bin.has_verified_utf8(&(4..7)));
        assert!(bin.has_verified_utf8(&(4..6)));
        assert!(!bin.has_verified_utf8(&(5..7))); // starts mid-char
        assert!(!bin.has_verified_utf8(&(4..5))); // ends mid-char
        assert!(!bin.has_verified_utf8(&(0..7))); // prefix not verified yet

        bin.mark_verified_utf8(0..4);
        assert!(bin.has_verified_utf8(&(0..7))); // merged to 0..7!
        assert!(bin.has_verified_utf8(&(1..6))); // "é ç"
        assert!(!bin.has_verified_utf8(&(2..7))); // starts on continuation byte
        assert!(!bin.has_verified_utf8(&(0..2))); // ends on continuation byte
        assert!(!bin.has_verified_utf8(&(1..5))); // ends on continuation byte

        // Static binary keeps `const fn` construction and tracks spans too.
        static STATIC_BIN: TrackedBinBox = TrackedBinBox::from_static("hello".as_bytes());
        assert!(!STATIC_BIN.has_verified_utf8(&(0..5)));
        STATIC_BIN.mark_verified_utf8(0..5);
        assert!(STATIC_BIN.has_verified_utf8(&(1..4)));
    }
}
