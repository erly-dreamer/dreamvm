//! Unified `HDR_COLD_HANDLE` (`0x5D`) resource & magic-ref table (`ColdResourceTable`),
//! `CR-8` deferred `catch_unwind`-contained `PendingFinalizerQueue` drain with external
//! `ResourceArc<T>` keep-ref lifecycle tracking, and call-scoped `OriginAlloc<Binary>`
//! `BytePinSlab` for `#![forbid(unsafe_code)]` Rustler / BIF slicing.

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
use crate::origin_alloc::{Binary, OriginAlloc};
use crate::region::{HeapMut, TurnRead};

const NO_FREE_SLOT: u32 = u32::MAX;
const DEFAULT_PIN_PAGE_SIZE: usize = 4096;

/// Sub-kind stored in `HeaderWord.flags()` (`bits 7..15`) of `HDR_COLD_HANDLE` (`0x5D`).
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ColdKind {
    Resource = 1,
    MagicRef = 2,
}

impl ColdKind {
    #[inline(always)]
    pub const fn from_u8(v: u8) -> Option<Self> {
        match v {
            1 => Some(Self::Resource),
            2 => Some(Self::MagicRef),
            _ => None,
        }
    }
}

/// Generational handle identifying a live slot in `ColdResourceTable`.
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

/// Allocates a 2-word `HDR_COLD_HANDLE` boxed handle (`[header(kind, generation), slot_idx]`) on `HeapMut`.
#[inline]
pub fn alloc_cold_handle_in_heap(heap: &mut HeapMut<'_>, id: ColdHandleId) -> RawWord {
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

/// Reads a `ColdHandleId` from a `HeapMut` (supporting `Young`, `Old`, `Literal`, and `OverflowScratch`).
#[inline]
pub fn read_cold_handle_in_heap(heap: &HeapMut<'_>, raw: RawWord) -> Option<ColdHandleId> {
    let tail = heap.object_tail(raw, TAG_BOXED)?;
    let pair = tail.get(..2)?;
    decode_cold_handle_words(pair[0], pair[1])
}

/// Reads a `ColdHandleId` from a `TurnRead` scope.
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
    let generation = hw.payload() as u32;
    Some(ColdHandleId {
        slot_idx: slot_w.0 as u32,
        generation,
        kind,
    })
}

struct ResourceLifecycle {
    keep_count: AtomicUsize,
    deferred_on_keep_drop: Mutex<Option<ResourceEntry>>,
    pending_sink: Weak<Mutex<VecDeque<PendingFinalizer>>>,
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
                let fin = PendingFinalizer {
                    kind: ColdEntry::Resource(res_entry),
                };
                if let Some(sink) = self.0.pending_sink.upgrade() {
                    sink.lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .push_back(fin);
                } else {
                    let _ = catch_unwind(AssertUnwindSafe(move || fin.run_destructor()));
                }
            }
        }
    }
}

/// Typed NIF/BIF handle wrapping `Arc<T>` alongside an optional `ColdHandleId` and keep-ref guard.
/// While any `ResourceArc<T>` clone obtained from `ColdResourceTable` remains alive, retiring the
/// table slot defers `dtor` execution and `ResourceMonitor` firing until the last `ResourceArc<T>`
/// also drops (matching OTP `enif_keep_resource` / `enif_release_resource`).
pub struct ResourceArc<T: Any + Send + Sync + 'static> {
    inner: Arc<T>,
    handle: Option<ColdHandleId>,
    keep_guard: Option<KeepGuard>,
}

impl<T: Any + Send + Sync + 'static + fmt::Debug> fmt::Debug for ResourceArc<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ResourceArc")
            .field("inner", &self.inner)
            .field("handle", &self.handle)
            .finish()
    }
}

impl<T: Any + Send + Sync + 'static> Clone for ResourceArc<T> {
    #[inline]
    fn clone(&self) -> Self {
        Self {
            inner: Arc::clone(&self.inner),
            handle: self.handle,
            keep_guard: self.keep_guard.clone(),
        }
    }
}

impl<T: Any + Send + Sync + 'static> Deref for ResourceArc<T> {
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
        }
    }

    #[inline]
    pub fn from_arc(inner: Arc<T>, handle: Option<ColdHandleId>) -> Self {
        Self {
            inner,
            handle,
            keep_guard: None,
        }
    }

    #[inline(always)]
    pub fn handle(&self) -> Option<ColdHandleId> {
        self.handle
    }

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

struct ResourceEntry {
    arc: Arc<dyn Any + Send + Sync + 'static>,
    dtor: Option<Mutex<ResourceDtor>>,
    monitors: Vec<ResourceMonitor>,
    lifecycle: Arc<ResourceLifecycle>,
}

enum ColdEntry {
    Resource(ResourceEntry),
    MagicRef(MagicRefPayload),
}

struct ColdSlot {
    generation: u32,
    entry: Option<ColdEntry>,
    next_free: u32,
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
            ColdEntry::MagicRef(_) => Vec::new(),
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
        }
    }
}

/// Summary produced by draining `PendingFinalizerQueue` (`CR-8`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FinalizerDrainStats {
    pub drained_resources: usize,
    pub drained_magic_refs: usize,
    pub panicked_destructors: usize,
    pub monitors_fired: Vec<ResourceMonitor>,
}

/// Deferred FIFO queue of retired cold handles drained iteratively (`while let Some(...)`)
/// inside `std::panic::catch_unwind` without holding any table or heap borrow.
#[derive(Default)]
pub struct PendingFinalizerQueue {
    queue: VecDeque<PendingFinalizer>,
}

impl PendingFinalizerQueue {
    #[inline]
    pub fn new() -> Self {
        Self {
            queue: VecDeque::new(),
        }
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

    /// Drains all queued finalizers iteratively inside `catch_unwind`, isolating panics
    /// so sibling destructors and monitor notifications always run.
    pub fn drain_all(&mut self) -> FinalizerDrainStats {
        let mut stats = FinalizerDrainStats::default();
        while let Some(mut fin) = self.queue.pop_front() {
            let is_res = fin.is_resource();
            let mut monitors = fin.take_monitors();
            stats.monitors_fired.append(&mut monitors);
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

/// Unified generational table backing `HDR_COLD_HANDLE` (`0x5D`) `ResourceArc`s and `MagicRef`s.
pub struct ColdResourceTable {
    slots: Vec<ColdSlot>,
    free_head: u32,
    live_count: usize,
    pending_sink: Arc<Mutex<VecDeque<PendingFinalizer>>>,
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
            pending_sink: Arc::new(Mutex::new(VecDeque::new())),
        }
    }

    pub fn with_capacity(cap: usize) -> Self {
        Self {
            slots: Vec::with_capacity(cap),
            free_head: NO_FREE_SLOT,
            live_count: 0,
            pending_sink: Arc::new(Mutex::new(VecDeque::new())),
        }
    }

    fn with_shared_sink(pending_sink: Arc<Mutex<VecDeque<PendingFinalizer>>>) -> Self {
        Self {
            slots: Vec::new(),
            free_head: NO_FREE_SLOT,
            live_count: 0,
            pending_sink,
        }
    }

    #[inline(always)]
    pub fn live_count(&self) -> usize {
        self.live_count
    }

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
            let generation = 1u32;
            self.slots.push(ColdSlot {
                generation,
                entry: Some(entry),
                next_free: NO_FREE_SLOT,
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
        let arc: Arc<dyn Any + Send + Sync + 'static> = Arc::new(value);
        let lifecycle = self.new_lifecycle(0);
        self.alloc_entry(
            ColdKind::Resource,
            ColdEntry::Resource(ResourceEntry {
                arc,
                dtor: None,
                monitors: Vec::new(),
                lifecycle,
            }),
        )
    }

    /// Inserts a typed resource with an optional `FnOnce(&dyn Any) + Send` destructor callback.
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
                arc,
                dtor: Some(Mutex::new(Box::new(dtor))),
                monitors: Vec::new(),
                lifecycle,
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
        let dyn_arc: Arc<dyn Any + Send + Sync + 'static> = Arc::clone(&arc) as _;
        let lifecycle = self.new_lifecycle(1);
        let guard = KeepGuard(Arc::clone(&lifecycle));
        let id = self.alloc_entry(
            ColdKind::Resource,
            ColdEntry::Resource(ResourceEntry {
                arc: dyn_arc,
                dtor: dtor.map(Mutex::new),
                monitors: Vec::new(),
                lifecycle,
            }),
        );
        let res_arc = ResourceArc {
            inner: arc,
            handle: Some(id),
            keep_guard: Some(guard),
        };
        (id, res_arc)
    }

    /// Inserts a `MagicRef` payload (`counters`, `atomics`, `persistent_term`, `alias`).
    pub fn alloc_magic_ref(&mut self, payload: MagicRefPayload) -> ColdHandleId {
        self.alloc_entry(ColdKind::MagicRef, ColdEntry::MagicRef(payload))
    }

    /// Type-checked `O(1)` lookup by generational `(slot_idx, generation)` with zero `panic_bounds_check`
    /// and zero `sret` spills.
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

    /// Non-generic `--emit=asm` verification probe for `ColdResourceTable::get` (`0` `sret`, `0` `panic_bounds_check`).
    #[inline(never)]
    pub fn get_probe(&self, slot_idx: u32, generation: u32) -> Option<&u64> {
        self.get::<u64>(slot_idx, generation)
    }

    /// Non-generic `O(1)` lookup returning `&dyn Any` (`0` `sret`, `0` `panic_bounds_check`).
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

    /// Clones a typed `ResourceArc<T>` out of a live resource slot, incrementing its keep-ref count
    /// so `retire` defers `dtor` & `ResourceMonitor` firing until this `ResourceArc<T>` drops.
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
        })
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

    fn enqueue_or_defer_retired_entry(&self, entry: ColdEntry) {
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
                        return;
                    }
                    drop(deferred);
                }
                self.pending_sink
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .push_back(PendingFinalizer {
                        kind: ColdEntry::Resource(res),
                    });
            }
            ColdEntry::MagicRef(payload) => {
                self.pending_sink
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .push_back(PendingFinalizer {
                        kind: ColdEntry::MagicRef(payload),
                    });
            }
        }
    }

    /// Retires `(slot_idx, generation)` immediately (invalidating the generation and recycling the slot
    /// onto the free list). If zero external `ResourceArc<T>` keep-refs are live, enqueues its payload
    /// onto `PendingFinalizerQueue`; otherwise defers finalization until the last `ResourceArc<T>` drops.
    pub fn retire(&mut self, slot_idx: u32, generation: u32) -> bool {
        let Some(slot) = self.slots.get_mut(slot_idx as usize) else {
            return false;
        };
        if slot.generation != generation {
            return false;
        }
        let Some(entry) = slot.entry.take() else {
            return false;
        };
        let next_gen = slot.generation.wrapping_add(1);
        slot.generation = if next_gen == 0 { 1 } else { next_gen };
        slot.next_free = self.free_head;
        self.free_head = slot_idx;
        self.live_count -= 1;
        self.enqueue_or_defer_retired_entry(entry);
        true
    }

    /// Retires a handle by `ColdHandleId` (checks kind and generation).
    pub fn retire_handle(&mut self, id: ColdHandleId) -> bool {
        let Some(slot) = self.slots.get(id.slot_idx as usize) else {
            return false;
        };
        let expected_match = match slot.entry.as_ref() {
            Some(ColdEntry::Resource(_)) => id.kind == ColdKind::Resource,
            Some(ColdEntry::MagicRef(_)) => id.kind == ColdKind::MagicRef,
            None => false,
        };
        if !expected_match {
            return false;
        }
        self.retire(id.slot_idx, id.generation)
    }

    /// Extracts ready items into a `PendingFinalizerQueue` (preserving the shared sink for any
    /// still-live `ResourceArc<T>` keep-refs) so the caller can drop all table/heap borrows
    /// before running destructors.
    pub fn take_pending(&mut self) -> PendingFinalizerQueue {
        let items =
            core::mem::take(&mut *self.pending_sink.lock().unwrap_or_else(|e| e.into_inner()));
        PendingFinalizerQueue { queue: items }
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
        let mut remaining = Vec::new();
        for slot in &mut self.slots {
            if let Some(entry) = slot.entry.take() {
                self.live_count = self.live_count.saturating_sub(1);
                remaining.push(entry);
            }
        }
        for entry in remaining {
            self.enqueue_or_defer_retired_entry(entry);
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

struct SharedColdInner {
    next_shard: AtomicUsize,
    pending_sink: Arc<Mutex<VecDeque<PendingFinalizer>>>,
    shards: [ColdShard; SHARED_COLD_SHARDS],
}

impl Default for SharedColdInner {
    fn default() -> Self {
        let pending_sink = Arc::new(Mutex::new(VecDeque::new()));
        let shards = core::array::from_fn(|_| {
            ColdShard(RwLock::new(ColdResourceTable::with_shared_sink(
                Arc::clone(&pending_sink),
            )))
        });
        Self {
            next_shard: AtomicUsize::new(0),
            pending_sink,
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

    pub fn live_count(&self) -> usize {
        self.inner
            .shards
            .iter()
            .map(|s| s.0.read().unwrap_or_else(|e| e.into_inner()).live_count())
            .sum()
    }

    pub fn slot_capacity(&self) -> usize {
        self.inner
            .shards
            .iter()
            .map(|s| {
                s.0.read()
                    .unwrap_or_else(|e| e.into_inner())
                    .slot_capacity()
            })
            .sum()
    }

    pub fn pending_count(&self) -> usize {
        self.inner
            .pending_sink
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .len()
    }

    pub fn alloc_resource<T: Any + Send + Sync + 'static>(&self, value: T) -> ColdHandleId {
        let shard_idx = self.pick_alloc_shard();
        let mut id = self.inner.shards[shard_idx]
            .0
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .alloc_resource(value);
        id.slot_idx = Self::encode_slot(shard_idx, id.slot_idx);
        id
    }

    pub fn alloc_resource_with_dtor<T: Any + Send + Sync + 'static>(
        &self,
        value: T,
        dtor: impl FnOnce(&dyn Any) + Send + 'static,
    ) -> ColdHandleId {
        let shard_idx = self.pick_alloc_shard();
        let mut id = self.inner.shards[shard_idx]
            .0
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .alloc_resource_with_dtor(value, dtor);
        id.slot_idx = Self::encode_slot(shard_idx, id.slot_idx);
        id
    }

    pub fn alloc_resource_arc<T: Any + Send + Sync + 'static>(
        &self,
        arc: Arc<T>,
        dtor: Option<ResourceDtor>,
    ) -> (ColdHandleId, ResourceArc<T>) {
        let shard_idx = self.pick_alloc_shard();
        let (mut id, mut res_arc) = self.inner.shards[shard_idx]
            .0
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .alloc_resource_arc(arc, dtor);
        id.slot_idx = Self::encode_slot(shard_idx, id.slot_idx);
        res_arc.handle = Some(id);
        (id, res_arc)
    }

    pub fn alloc_magic_ref(&self, payload: MagicRefPayload) -> ColdHandleId {
        let shard_idx = self.pick_alloc_shard();
        let mut id = self.inner.shards[shard_idx]
            .0
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .alloc_magic_ref(payload);
        id.slot_idx = Self::encode_slot(shard_idx, id.slot_idx);
        id
    }

    #[inline]
    pub fn with_resource<T: Any + Send + Sync + 'static, R>(
        &self,
        slot_idx: u32,
        generation: u32,
        f: impl FnOnce(&T) -> R,
    ) -> Option<R> {
        let (shard_idx, local_slot) = Self::decode_slot(slot_idx);
        let guard = self.inner.shards[shard_idx]
            .0
            .read()
            .unwrap_or_else(|e| e.into_inner());
        let val = guard.get::<T>(local_slot, generation)?;
        Some(f(val))
    }

    #[inline]
    pub fn get_resource_arc<T: Any + Send + Sync + 'static>(
        &self,
        slot_idx: u32,
        generation: u32,
    ) -> Option<ResourceArc<T>> {
        let (shard_idx, local_slot) = Self::decode_slot(slot_idx);
        let mut res_arc = self.inner.shards[shard_idx]
            .0
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .get_resource_arc::<T>(local_slot, generation)?;
        res_arc.handle = Some(ColdHandleId {
            slot_idx,
            generation,
            kind: ColdKind::Resource,
        });
        Some(res_arc)
    }

    pub fn add_monitor(&self, slot_idx: u32, generation: u32, monitor: ResourceMonitor) -> bool {
        let (shard_idx, local_slot) = Self::decode_slot(slot_idx);
        self.inner.shards[shard_idx]
            .0
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .add_monitor(local_slot, generation, monitor)
    }

    pub fn retire(&self, slot_idx: u32, generation: u32) -> bool {
        let (shard_idx, local_slot) = Self::decode_slot(slot_idx);
        self.inner.shards[shard_idx]
            .0
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .retire(local_slot, generation)
    }

    pub fn retire_handle(&self, mut id: ColdHandleId) -> bool {
        let (shard_idx, local_slot) = Self::decode_slot(id.slot_idx);
        id.slot_idx = local_slot;
        self.inner.shards[shard_idx]
            .0
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .retire_handle(id)
    }

    fn pop_one_pending(&self) -> Option<PendingFinalizer> {
        self.inner
            .pending_sink
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .pop_front()
    }

    /// Drains all pending finalizers (and any linked resources retired by those finalizers)
    /// iteratively in `O(1)` stack space, holding zero locks during each `catch_unwind` call.
    pub fn drain_finalizers(&self) -> FinalizerDrainStats {
        let mut stats = FinalizerDrainStats::default();
        while let Some(mut fin) = self.pop_one_pending() {
            let is_res = fin.is_resource();
            let mut monitors = fin.take_monitors();
            stats.monitors_fired.append(&mut monitors);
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

// ============================================================================
// Call-Scoped `BytePinSlab` (`OriginAlloc<Binary>`) for Zero-Unsafe `Binary<'call>`
// ============================================================================

struct PinPage {
    buf: Box<[u8], OriginAlloc<Binary>>,
    used: usize,
}

/// Opaque handle referencing a byte slice pinned inside a `BytePinSlab`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PinHandle {
    page_idx: u32,
    start: u32,
    len: u32,
}

/// Result of pinning a BEAM binary for a `'call`: either zero-copy into `OffHeapBinTable`
/// or materialized inside `BytePinSlab`.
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
/// `0` `unsafe` and exact `OriginAlloc<Binary>` release (`0` live bytes on `Drop`).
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
        match pinned {
            PinnedBin::BorrowedRefc { bin_id, start, len } => {
                let end = start.checked_add(len)?;
                let full = read.bins().get_slice(bin_id, end)?;
                full.get(start..end)
            }
            PinnedBin::Slab(handle) => self.get(handle),
        }
    }
}
