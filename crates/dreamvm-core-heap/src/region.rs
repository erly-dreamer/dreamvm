//! Generational per-actor `RegionOwner` (`Young`, `Old`, `Literal`), `OriginAlloc`-backed
//! slabs (`Vec<RawWord, OriginAlloc<Processes>>`), `bin_vheap` off-heap binary pressure
//! tracking, `std::mem::DropGuard` (`1.100.0`) transactional bump checkpoints, lifetime-branded
//! `TurnRead<'a, 'turn>`, and 4-phase Cheney copying Minor GC + `OverflowScratch` DAG promotion.

use core::hint::cold_path;
use core::marker::PhantomData;
use std::collections::HashMap;
use std::mem::DropGuard;
use std::ops::Range;
use std::sync::Arc;

use dreamvm_core_word::{
    BrandWord, FLATMAP_FLAG_ALL_ATOMS, FLATMAP_FLAG_SORTED_CANON, HDR_BIG_INT, HDR_CLOSURE,
    HDR_COLD_HANDLE, HDR_EXTERNAL_ID, HDR_FLATMAP, HDR_FLOAT, HDR_HAMT_NODE, HDR_HEAP_BIN,
    HDR_LOCAL_REF, HDR_MATCH_CTX, HDR_NATIVE_REC, HDR_REFC_BIN, HDR_SUB_BIN, HDR_SUBTAG_MASK,
    HDR_TUPLE, RawWord, SPACE_LITERAL, SPACE_OLD, SPACE_YOUNG, TAG_BOXED, TAG_CONS, TAG_HEADER,
    TAG_MASK, TAG_TUPLE,
};

use crate::cold_resources::{ColdCustodyTable, ColdRef, cold_handle_key};
use crate::literal_pool::{LiteralPool, LiteralSnapshot};
use crate::origin_alloc::{Binary, OriginAlloc, Processes};
use crate::otp_extent::{OtpExtent, QueuedFragments};
use crate::term_size::otp_extra_words;

const NO_FREE_BIN: u32 = u32::MAX;
/// A process's initial binary virtual heap, in bytes: `BIN_VH_MIN_SIZE`, the 46422
/// words of `erts_next_heap_size(VH_DEFAULT_SIZE, 0)` (erl_gc.c).
pub const DEFAULT_BIN_VHEAP_LIMIT: usize = 46_422 * core::mem::size_of::<RawWord>();

/// Stack words below the stack top that runtime code leaves to the emulator,
/// `S_REDZONE` (erl_vm.h), as OTP's x86-64 native-stack JIT (`[jit:ns]`) sets it.
pub const S_REDZONE: usize = 3;

/// Words OTP keeps free between a process's heap top and its stack, `S_RESERVED`
/// (erl_vm.h): one continuation pointer (`CP_SIZE`) plus the redzone.
pub const S_RESERVED: usize = 1 + S_REDZONE;

pub type ProcWordVec = Vec<RawWord, OriginAlloc<Processes>>;

/// The binary virtual-heap charge of a `byte_len`-byte off-heap binary, in bytes: OTP
/// charges each reference its size in whole words (`OH_OVERHEAD(oh, size /
/// sizeof(Eterm))`, erl_gc.c and copy.c).
#[inline(always)]
#[must_use]
pub const fn vheap_charge(byte_len: usize) -> usize {
    byte_len & !(core::mem::size_of::<RawWord>() - 1)
}
pub type TrackedBinVec = Vec<u8, OriginAlloc<Binary>>;

/// Immutable off-heap binary bytes tracked under the `Binary` category.
///
/// A resource binary (`enif_make_resource_binary`) also holds custody of its
/// native resource, so the resource lives while any term refers to the bytes,
/// and the binary decodes back to that resource.
pub struct TrackedBinBox {
    bytes: Box<[u8], OriginAlloc<Binary>>,
    resource: Option<ColdRef>,
    /// The allocation `binary:referenced_byte_size/1` reports: OTP's `orig_size`,
    /// which a writable binary keeps when it is pinned, at least the length.
    orig_size: usize,
}

impl TrackedBinBox {
    /// Bytes that belong to `resource`.
    #[must_use]
    pub fn with_resource(bytes: &[u8], resource: ColdRef) -> Self {
        Self {
            resource: Some(resource),
            ..alloc_tracked_bin_box(bytes)
        }
    }

    /// The native resource these bytes belong to, if any.
    #[inline]
    #[must_use]
    pub fn resource(&self) -> Option<&ColdRef> {
        self.resource.as_ref()
    }

    /// Bytes this box charges to a heap's virtual binary heap: its resource's OTP
    /// magic-binary size ([`ColdRef::orig_size`]) when it has one, else its length.
    ///
    /// OTP charges a resource binary's `BinRef` the magic binary's `orig_size`, not the
    /// window it exposes (`erts_wrap_refc_bitstring`, `erl_bits.c`).
    #[inline]
    #[must_use]
    pub fn vheap_bytes(&self) -> usize {
        match self.resource.as_ref().map(ColdRef::orig_size) {
            Some(orig_size) if orig_size != 0 => orig_size,
            _ => self.bytes.len(),
        }
    }

    /// A copy of the first `len` bytes, belonging to the same resource.
    #[must_use]
    pub fn prefix(&self, len: usize) -> Option<Self> {
        Some(Self {
            resource: self.resource.clone(),
            orig_size: self.orig_size.max(len),
            ..alloc_tracked_bin_box(self.bytes.get(..len)?)
        })
    }

    /// The allocation size `binary:referenced_byte_size/1` reports.
    #[inline]
    #[must_use]
    pub fn orig_size(&self) -> usize {
        self.orig_size
    }
}

impl From<TrackedBinVec> for TrackedBinBox {
    fn from(bytes: TrackedBinVec) -> Self {
        let orig_size = bytes.len();
        Self {
            bytes: bytes.into_boxed_slice(),
            resource: None,
            orig_size,
        }
    }
}

impl core::ops::Deref for TrackedBinBox {
    type Target = [u8];

    #[inline(always)]
    fn deref(&self) -> &[u8] {
        &self.bytes
    }
}

impl AsRef<[u8]> for TrackedBinBox {
    #[inline(always)]
    fn as_ref(&self) -> &[u8] {
        &self.bytes
    }
}

/// Allocates a [`TrackedBinBox`] copy of `bytes`.
pub fn alloc_tracked_bin_box(bytes: &[u8]) -> TrackedBinBox {
    let mut vec: TrackedBinVec = Vec::with_capacity_in(bytes.len(), OriginAlloc::new());
    vec.extend_from_slice(bytes);
    vec.into()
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

pub struct BinSlot {
    pub backing: Option<BinBacking>,
    /// For a `Writable` backing, OTP's `apparent_size`: the bytes its writers
    /// have claimed, which pinning the binary shrinks it to.
    pub apparent: usize,
    pub next_free: u32,
    pub in_old: bool,
    pub marked_young: bool,
    /// A literal-area release made this reference for an unread message, the copy OTP
    /// puts in the message's own heap fragment. It charges nothing until the message
    /// is received or a collection reaches it from outside an off-heap queue's unread
    /// messages.
    pub deferred: bool,
}

/// Per-actor off-heap binary table (`MSO` / `ProcBin` equivalent with `O(1)` indexed access).
pub struct OffHeapBinTable {
    pub slots: Vec<BinSlot, OriginAlloc<Processes>>,
    free_head: u32,
    /// How many slots are [`BinSlot::deferred`], so a receive looks for them only
    /// while there are any.
    deferred: u32,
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
            deferred: 0,
        }
    }

    fn insert_backing(&mut self, backing: BinBacking) -> u32 {
        let apparent = match &backing {
            BinBacking::Writable(vec) => vec.len(),
            BinBacking::Shared(_) => 0,
        };
        let free_idx = self.free_head;
        if let Some(slot) = self.slots.get_mut(free_idx as usize) {
            self.free_head = slot.next_free;
            slot.backing = Some(backing);
            slot.apparent = apparent;
            slot.next_free = NO_FREE_BIN;
            slot.in_old = false;
            slot.marked_young = false;
            slot.deferred = false;
            free_idx
        } else {
            let idx = self.slots.len() as u32;
            self.slots.push(BinSlot {
                backing: Some(backing),
                apparent,
                next_free: NO_FREE_BIN,
                in_old: false,
                marked_young: false,
                deferred: false,
            });
            idx
        }
    }

    /// Whether binary `id` charges nothing in this pass: it is [`BinSlot::deferred`] and
    /// reached only from an off-heap queue's unread messages (`uncharged_pass`). A
    /// reference from anywhere else ends the deferral.
    pub(crate) fn defers_charge(&mut self, id: u32, uncharged_pass: bool) -> bool {
        let Some(slot) = self.slots.get_mut(id as usize) else {
            return false;
        };
        if uncharged_pass {
            slot.deferred
        } else {
            if core::mem::take(&mut slot.deferred) {
                self.deferred -= 1;
            }
            false
        }
    }

    /// Defers the charge of binary `id` ([`BinSlot::deferred`]).
    pub(crate) fn defer_charge(&mut self, id: u32) {
        if let Some(slot) = self.slots.get_mut(id as usize)
            && !core::mem::replace(&mut slot.deferred, true)
        {
            self.deferred += 1;
        }
    }

    /// Ends the deferral of binary `id`, returning whether it was deferred.
    pub(crate) fn take_deferred(&mut self, id: u32) -> bool {
        let taken = self
            .slots
            .get_mut(id as usize)
            .is_some_and(|slot| core::mem::take(&mut slot.deferred));
        if taken {
            self.deferred -= 1;
        }
        taken
    }

    /// How many binaries are [`BinSlot::deferred`].
    #[inline(always)]
    pub(crate) fn deferred_count(&self) -> u32 {
        self.deferred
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

    /// Records that a writer of writable binary `id` has claimed `bytes` bytes
    /// (OTP's `apparent_size`).
    pub fn set_apparent(&mut self, id: u32, bytes: usize) {
        if let Some(slot) = self.slots.get_mut(id as usize) {
            slot.apparent = bytes;
        }
    }

    #[inline(always)]
    pub fn get_slice(&self, id: u32, byte_len: usize) -> Option<&[u8]> {
        let backing = self.slots.get(id as usize)?.backing.as_ref()?;
        backing.as_slice().get(..byte_len)
    }

    /// Freezes a `Writable` buffer into `Shared(Arc<TrackedBinBox>)` when sent across actors,
    /// returning a cloned `Arc` handle with zero subsequent copies.
    ///
    /// Freezing pins the binary as `erts_pin_writable_binary` does: it keeps its
    /// allocation unless shrinking it to its apparent size saves 8 bytes or more.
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
                let capacity = vec.capacity();
                let pinned = if capacity.saturating_sub(slot.apparent) >= 8 {
                    slot.apparent
                } else {
                    capacity
                };
                let shared = Arc::new(TrackedBinBox {
                    orig_size: pinned.max(byte_len),
                    ..alloc_tracked_bin_box(prefix)
                });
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

    #[inline(always)]
    /// Marks binary `id`, whose heap object holds `byte_len` bytes, as reachable and returns
    /// the bytes it charges to the virtual binary heap ([`TrackedBinBox::vheap_bytes`]),
    /// before [`vheap_charge`] rounds them to whole words.
    pub(crate) fn mark_young(&mut self, id: u32, byte_len: usize) -> usize {
        let Some(slot) = self.slots.get_mut(id as usize) else {
            return byte_len;
        };
        slot.marked_young = true;
        Self::slot_charged_bytes(slot, byte_len)
    }

    /// Marks binary `id` as promoted to the old generation. Returns the bytes it charges to
    /// the old virtual binary heap the first time, before [`vheap_charge`] rounds them, and
    /// `None` once it is already old.
    #[inline(always)]
    pub(crate) fn mark_promoted_old(&mut self, id: u32, byte_len: usize) -> Option<usize> {
        let slot = self.slots.get_mut(id as usize)?;
        let newly_old = !slot.in_old;
        slot.in_old = true;
        newly_old.then(|| Self::slot_charged_bytes(slot, byte_len))
    }

    /// The allocation binary `id` reports to `binary:referenced_byte_size/1`:
    /// a resource binary's magic-binary size, a writable binary's capacity, else
    /// the allocation it was made or pinned with.
    pub fn referenced_bytes(&self, id: u32, byte_len: usize) -> usize {
        match self.slots.get(id as usize).and_then(|s| s.backing.as_ref()) {
            Some(BinBacking::Shared(shared)) if shared.resource().is_some() => shared.vheap_bytes(),
            Some(BinBacking::Shared(shared)) => shared.orig_size().max(byte_len),
            Some(BinBacking::Writable(vec)) => vec.capacity().max(byte_len),
            None => byte_len,
        }
    }

    /// The bytes binary `id`, whose heap object holds `byte_len` bytes, charges to a
    /// virtual binary heap: a resource binary's OTP magic-binary size, else `byte_len`.
    #[inline]
    pub fn charged_bytes(&self, id: u32, byte_len: usize) -> usize {
        self.slots
            .get(id as usize)
            .map_or(byte_len, |slot| Self::slot_charged_bytes(slot, byte_len))
    }

    #[inline(always)]
    fn slot_charged_bytes(slot: &BinSlot, byte_len: usize) -> usize {
        match &slot.backing {
            Some(BinBacking::Shared(shared)) if shared.resource().is_some() => shared.vheap_bytes(),
            _ => byte_len,
        }
    }

    pub(crate) fn sweep_unmarked_young(&mut self) -> usize {
        let mut swept = 0;
        for (idx, slot) in self.slots.iter_mut().enumerate() {
            if slot.backing.is_some() && !slot.in_old && !slot.marked_young {
                if core::mem::take(&mut slot.deferred) {
                    self.deferred -= 1;
                }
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

/// Cold spill arena created lazily only if `Young` fills mid-BIF before a safe GC point.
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
    pub fn alloc_tuple2(&mut self, a: RawWord, b: RawWord) -> RawWord {
        cold_path();
        let idx = self.words.len();
        self.words.push(RawWord::tuple_header(2));
        self.words.push(a);
        self.words.push(b);
        RawWord::overflow_ref(TAG_TUPLE, idx)
    }

    #[inline(never)]
    #[cold]
    pub fn alloc_tuple(&mut self, elems: &[RawWord]) -> RawWord {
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

/// Packs `&[u8]` into `RawWord` slots in little-endian native word order using Rust `1.88`
/// `[u8]::as_chunks::<8>()`.
#[inline(always)]
pub fn pack_bytes_le_into_slice(dst: &mut [RawWord], bytes: &[u8]) {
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
    pub copied_young_words: usize,
    pub promoted_old_words: usize,
    pub materialized_overflow_words: usize,
    pub swept_offheap_bins: usize,
    pub swept_cold_handles: usize,
    pub surviving_bin_vheap_young: usize,
}

/// Pre-validated turn read view over `[Young, Old, Literal, Detached]`.
/// `spaces` is placed at byte offset 0 (`#[repr(C)]`) so `spaces[(w >> 3) & 3]` compiles
/// to a single branchless indexed load with zero bounds checks.
#[derive(Clone, Copy)]
#[repr(C)]
pub struct TurnRead<'a, 'turn> {
    spaces: [&'a [RawWord]; 4],
    bins: &'a OffHeapBinTable,
    _brand: PhantomData<fn(&'turn ()) -> &'turn ()>,
}

impl<'a, 'turn> TurnRead<'a, 'turn> {
    #[inline(always)]
    pub const fn new(spaces: [&'a [RawWord]; 4], bins: &'a OffHeapBinTable) -> Self {
        Self {
            spaces,
            bins,
            _brand: PhantomData,
        }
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
        let w = word.raw().0;
        if (w & TAG_MASK) != TAG_CONS {
            return None;
        }
        let idx = (w >> 5) as usize;
        let pair = self.space_slice(w).get(idx..idx + 2)?;
        Some((
            BrandWord::from_raw_unchecked_brand(pair[0]),
            BrandWord::from_raw_unchecked_brand(pair[1]),
        ))
    }

    #[inline(always)]
    pub fn tuple_element_1based(
        &self,
        word: BrandWord<'turn>,
        index_1based: usize,
    ) -> Option<BrandWord<'turn>> {
        let w = word.raw().0;
        if (w & TAG_MASK) != TAG_TUPLE || index_1based == 0 {
            return None;
        }
        let idx = (w >> 5) as usize;
        let slice = self.space_slice(w);
        let hdr = slice.get(idx)?.0;
        if (hdr & HDR_SUBTAG_MASK) != HDR_TUPLE {
            return None;
        }
        let arity = RawWord::header_payload(hdr);
        if index_1based > arity {
            return None;
        }
        let elem = *slice.get(idx.checked_add(index_1based)?)?;
        Some(BrandWord::from_raw_unchecked_brand(elem))
    }

    #[inline(always)]
    pub fn tuple_arity(&self, word: BrandWord<'turn>) -> Option<usize> {
        let w = word.raw().0;
        if (w & TAG_MASK) != TAG_TUPLE {
            return None;
        }
        let idx = (w >> 5) as usize;
        let hdr = self.space_slice(w).get(idx)?.0;
        if (hdr & HDR_SUBTAG_MASK) != HDR_TUPLE {
            return None;
        }
        Some(RawWord::header_payload(hdr))
    }

    #[inline(always)]
    pub fn as_float(&self, word: BrandWord<'turn>) -> Option<f64> {
        let w = word.raw().0;
        if (w & TAG_MASK) != TAG_BOXED {
            return None;
        }
        let idx = (w >> 5) as usize;
        let pair = self.space_slice(w).get(idx..idx + 2)?;
        if (pair[0].0 & HDR_SUBTAG_MASK) != HDR_FLOAT {
            return None;
        }
        Some(f64::from_bits(pair[1].0))
    }
}

/// What `call_memory` has counted of a heap's allocation.
#[derive(Clone, Debug)]
pub struct AllocationCount {
    /// Words allocated before the last collection, past what the one before it
    /// kept, with every recount applied; a recount can take more away than has
    /// been counted yet, so it is signed.
    pub before_gc: i64,
    /// `young_top` as the last collection left it (OTP's `high_water`).
    pub high_water: usize,
    /// Where on `young` the objects not yet recounted in OTP's layout begin.
    pub recount_from: usize,
}

/// `heap_bits_size` (erl_bits.h): an OTP heap bitstring's header and size
/// words, then its bytes in whole words.
const fn otp_heap_bits_words(bits: u64) -> i64 {
    (2 + bits.div_ceil(8).div_ceil(8)) as i64
}

/// `ERL_ONHEAP_BITS_LIMIT` (erl_bits.h): OTP keeps up to 64 bytes on the heap.
const OTP_ONHEAP_BITS_LIMIT: u64 = 64 * 8;
/// `ERL_SUB_BITS_SIZE` (erl_bits.h): an `ErlSubBits` is 5 words.
const OTP_SUB_BITS_WORDS: i64 = 5;
/// `ERL_REFC_BITS_SIZE` (erl_bits.h): a `BinRef` (3 words) and the
/// `ErlSubBits` (5) that refers to it; the off-heap bytes are not heap words.
const OTP_REFC_BITS_WORDS: i64 = 8;

/// OTP's words for a bitstring of `bits` built or copied whole: on the heap up
/// to `ERL_ONHEAP_BINARY_LIMIT`, else a reference to an off-heap binary.
const fn otp_bitstring_words(bits: u64) -> i64 {
    if bits <= OTP_ONHEAP_BITS_LIMIT {
        otp_heap_bits_words(bits)
    } else {
        OTP_REFC_BITS_WORDS
    }
}

/// Where a run of objects being recounted lies.
#[derive(Clone, Copy)]
enum RecountSpace {
    /// On `young`, from this index.
    Young(usize),
    /// In an `OverflowScratch`, from its start.
    Overflow,
}

/// The binary just recounted, which a sub-binary right after may complete.
#[derive(Clone, Copy)]
struct RecountedBinary {
    /// A pointer to it, as the sub-binary's `orig` holds it.
    word: RawWord,
    /// The OTP words counted for it.
    otp: i64,
    /// Whether appends are growing it.
    writable: bool,
}

/// How many more words the binaries among recounted objects take on OTP than
/// in DREAM's layout. A slice of another bitstring is copied onto the heap
/// when it fits, else it is an `ErlSubBits` (`erts_extracted_bitstring_size`,
/// erl_bits.h); a match context is an `ErlSubBits` too. DREAM builds a
/// bitstring that ends inside a byte as a binary with a sub-binary over it,
/// which OTP builds as one bitstring, even when the sub-binary went to
/// overflow scratch after the binary. A binary that appends are growing is
/// left as DREAM counts it, with its sub-binary: the append that made it
/// charges OTP's words.
#[derive(Default)]
struct LayoutRecount {
    delta: i64,
    last_binary: Option<RecountedBinary>,
}

impl LayoutRecount {
    fn scan(&mut self, words: &[RawWord], space: RecountSpace, writable: impl Fn(u32) -> bool) {
        let mut at = 0;
        while let Some(&word) = words.get(at) {
            if (word.0 & TAG_MASK) != TAG_HEADER {
                at += 2;
                self.last_binary = None;
                continue;
            }
            let Some(layout) = decode_header_layout(word.0) else {
                break;
            };
            let dream = layout.total_words as i64;
            let pointer = match space {
                RecountSpace::Young(base) => RawWord::direct(TAG_BOXED, SPACE_YOUNG, base + at),
                RecountSpace::Overflow => RawWord::overflow_ref(TAG_BOXED, at),
            };
            let mut binary = None;
            let otp = match word.0 & HDR_SUBTAG_MASK {
                HDR_REFC_BIN if words.get(at + 1).is_some_and(|id| writable(id.0 as u32)) => {
                    binary = Some(RecountedBinary {
                        word: pointer,
                        otp: dream,
                        writable: true,
                    });
                    Some(dream)
                }
                HDR_HEAP_BIN | HDR_REFC_BIN => {
                    let otp = otp_bitstring_words(RawWord::header_payload(word.0) as u64 * 8);
                    binary = Some(RecountedBinary {
                        word: pointer,
                        otp,
                        writable: false,
                    });
                    Some(otp)
                }
                HDR_SUB_BIN => match (words.get(at + 1), words.get(at + 2), words.get(at + 3)) {
                    (Some(&orig), Some(&byte_off), Some(&len)) => {
                        let (rem_bits, _) = RawWord::sub_bin_rem_bits(word.0);
                        let bits = len.0 * 8 + u64::from(rem_bits);
                        let built_whole = self
                            .last_binary
                            .filter(|b| rem_bits != 0 && byte_off.0 == 0 && orig == b.word);
                        Some(match built_whole {
                            Some(b) if b.writable => dream,
                            // The pair is one OTP bitstring, its binary already counted.
                            Some(b) => otp_bitstring_words(bits) - b.otp,
                            None if bits <= OTP_ONHEAP_BITS_LIMIT => otp_heap_bits_words(bits),
                            None => OTP_SUB_BITS_WORDS,
                        })
                    }
                    _ => None,
                },
                HDR_MATCH_CTX => Some(OTP_SUB_BITS_WORDS),
                _ => None,
            };
            if let Some(otp) = otp {
                self.delta += otp - dream;
            }
            self.last_binary = binary;
            at += layout.total_words.max(1);
        }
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

/// Disjoint borrow bundle returned by `RegionOwner::raw_bif_parts` for `BifCtx<'call>`.
pub struct RawBifParts<'a> {
    pub young: &'a mut [RawWord],
    pub young_top: &'a mut usize,
    pub old: &'a [RawWord],
    pub lit: &'a [RawWord],
    /// The version of the snapshot `lit` is.
    pub lit_version: u64,
    pub bins: &'a mut OffHeapBinTable,
    pub cold: &'a mut ColdCustodyTable,
    pub bin_vheap_young: &'a mut usize,
    pub bin_vheap_limit: usize,
    pub needs_gc: &'a mut bool,
}

/// Mutable allocation and inspection context over an actor's generational heap
/// (`Young` bump arena + `split_at_mut(young_top)` + cold `OverflowScratch` spill fallback).
pub struct HeapMut<'a> {
    pub young: &'a mut [RawWord],
    pub young_top: usize,
    pub old: &'a mut [RawWord],
    pub lit: &'a [RawWord],
    /// The version of the snapshot `lit` is ([`LiteralSnapshot::version`]).
    pub lit_version: u64,
    pub bins: &'a mut OffHeapBinTable,
    /// Custody of the cold handles this heap names; see [`ColdCustodyTable`].
    pub cold: &'a mut ColdCustodyTable,
    pub bin_vheap_young: usize,
    pub bin_vheap_limit: usize,
    pub needs_gc: bool,
    pub overflow: Option<OverflowScratch>,
    /// A newer literal snapshot this heap's owner adopts when the scope ends, so the
    /// process can read a literal pointer it was just handed (a `persistent_term`
    /// lookup). See [`Self::request_literals`].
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
            .map_or(self.lit_version, |l| l.version().max(self.lit_version));
        if lit.version() > current {
            self.lit_upgrade = Some(lit.clone());
        }
    }

    /// Runs `f` over this heap with `lit` as its literal space. `lit` must be newer
    /// than the heap's own snapshot, so every literal pointer the heap holds still
    /// resolves.
    pub fn with_literal_view<R>(
        &mut self,
        lit: &LiteralSnapshot,
        f: impl FnOnce(&mut HeapMut<'_>) -> R,
    ) -> R {
        debug_assert!(lit.version() >= self.lit_version);
        let mut view = HeapMut {
            young: &mut *self.young,
            young_top: self.young_top,
            old: &mut *self.old,
            lit,
            lit_version: lit.version(),
            bins: &mut *self.bins,
            cold: &mut *self.cold,
            bin_vheap_young: self.bin_vheap_young,
            bin_vheap_limit: self.bin_vheap_limit,
            needs_gc: self.needs_gc,
            overflow: self.overflow.take(),
            lit_upgrade: self.lit_upgrade.take(),
        };
        let out = f(&mut view);
        self.young_top = view.young_top;
        self.bin_vheap_young = view.bin_vheap_young;
        self.needs_gc = view.needs_gc;
        self.overflow = view.overflow;
        self.lit_upgrade = view.lit_upgrade;
        out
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
            .get_or_insert_with(|| OverflowScratch::with_capacity(64))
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
            SPACE_OLD => Some(&*self.old),
            SPACE_LITERAL => Some(self.lit),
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

    pub fn alloc_tuple(&mut self, elems: &[RawWord]) -> RawWord {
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

/// The reductions a collection costs the process that ran it, OTP's
/// `gc_cost` (erl_gc.c): a tenth of the live words it left, plus a hundredth of
/// the words a resize of the heap block moved, at least one and at most
/// `INT_MAX`.
#[must_use]
pub fn gc_cost(live_words: usize, resize_words: usize) -> u32 {
    let reds = (live_words / 10).saturating_add(resize_words / 100);
    reds.clamp(1, i32::MAX as usize) as u32
}

/// The binary virtual heap a collection leaves for `used` bytes of surviving
/// binaries in a `limit`-byte heap, at least `min` (`next_vheap_size`, erl_gc.c):
/// above 75% use it grows by the golden ratio, below 25% it halves.
#[must_use]
pub fn next_vheap_size(used: usize, limit: usize, min: usize) -> usize {
    let word = core::mem::size_of::<RawWord>();
    let (vheap, mut vheap_sz) = ((used / word) as u64, (limit / word) as u64);
    if vheap / 3 > vheap_sz / 4 {
        while vheap / 3 > vheap_sz / 4 {
            // OTP grows in `double` and truncates; a size that cannot grow stays.
            let grown = (vheap_sz as f64 * 1.618) as u64;
            if grown <= vheap_sz {
                break;
            }
            vheap_sz = grown;
        }
    } else if vheap < vheap_sz / 4 {
        vheap_sz >>= 1;
    }
    (vheap_sz as usize * word).max(min)
}

/// A young-generation allocation point that [`RegionOwner::rewind_young`] returns to.
#[derive(Clone, Copy, Debug)]
pub struct YoungMark {
    top: usize,
    len: usize,
    capacity: usize,
    fragment_words: usize,
    otp: OtpExtent,
    bin_vheap_young: usize,
    needs_gc: bool,
    gc_count: u32,
}

/// The young block a full sweep copies into.
#[derive(Clone, Copy)]
enum FullSweepBlock {
    /// A block of this many words, grown to hold every survivor if smaller.
    Words(usize),
    /// A block of exactly the survivors plus `extra_words`.
    Live { extra_words: usize },
}

/// Generational per-actor memory owner backed by `Vec<RawWord, OriginAlloc<Processes>>`.
///
/// `young` holds the process's heap block (OTP `HEAP_SIZE`) and the heap fragments
/// (`MBUF_SIZE`) that data which did not fit the block went into. `young_top` bumps over
/// both, so heap and fragment words interleave below it; `fragment_words` counts the
/// fragment words, and the block is the rest of `young`. A collection absorbs every
/// fragment into a new block of exactly the size OTP picks.
pub struct RegionOwner {
    pub young: ProcWordVec,
    pub young_top: usize,
    /// Words of `young[..young_top]` that sit in heap fragments rather than the block.
    pub fragment_words: usize,
    /// Where the last collection's survivors end (OTP's `high_water`), less those
    /// only an off-heap queue's unread messages reach, which OTP keeps in message
    /// fragments: the next minor collection promotes the words below it.
    pub young_mature_limit: usize,
    pub spare_young: ProcWordVec,
    pub old: ProcWordVec,
    pub old_top: usize,
    /// The words OTP's layout takes beyond the physical ones, by region
    /// ([`crate::otp_extent`]).
    pub(crate) otp: OtpExtent,
    /// The fragments' OTP words an off-heap queue's unread messages hold.
    pub(crate) queued: QueuedFragments,
    pub lit: LiteralSnapshot,
    pub bins: OffHeapBinTable,
    pub cold: ColdCustodyTable,
    pub bin_vheap_young: usize,
    pub bin_vheap_old: usize,
    /// The young binary virtual heap, in bytes (`bin_vheap_sz`); binaries charged
    /// beyond it ask for a collection.
    pub bin_vheap_limit: usize,
    /// The old binary virtual heap, in bytes (`bin_old_vheap_sz`).
    pub bin_old_vheap_limit: usize,
    pub needs_gc: bool,
    /// Minor collections since the last full sweep (`GEN_GCS`, a `Uint16` in
    /// erl_process.h).
    pub minor_gc_count: u16,
    /// Every collection this heap has run, minor and full, wrapping; never reset.
    pub gc_count: u32,
    /// The heap words allocated since `call_memory` first read this heap,
    /// counted only from then on.
    pub allocation_count: Option<Box<AllocationCount>>,
    /// A full sweep found the young block more than 75% used, so the next full
    /// sweep grows it one size step (`F_HEAP_GROW` in erl_gc.c).
    pub grow_at_next_full: bool,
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
            fragment_words: 0,
            young_mature_limit: 0,
            spare_young: alloc_zeroed_proc_vec(young_cap),
            old: alloc_zeroed_proc_vec(old_cap),
            old_top: 0,
            otp: OtpExtent::default(),
            queued: QueuedFragments::default(),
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
            allocation_count: None,
            grow_at_next_full: false,
        }
    }

    /// The words this heap has allocated since `call_memory` first asked, as
    /// OTP would hold them (`get_allocated_words`, beam_bp.c): what each
    /// collection found allocated since the one before, plus what has come
    /// since, with every binary counted in OTP's layout.
    pub fn otp_allocated_words(&mut self) -> u64 {
        let top = self.young_top;
        let count = self.allocation_count.get_or_insert_with(|| {
            Box::new(AllocationCount {
                before_gc: 0,
                high_water: top,
                recount_from: top,
            })
        });
        let from = count.recount_from.min(top);
        let bins = &self.bins;
        let mut recount = LayoutRecount::default();
        recount.scan(&self.young[from..top], RecountSpace::Young(from), |id| {
            bins.is_writable(id)
        });
        count.before_gc += recount.delta;
        count.recount_from = top;
        (count.before_gc + top.saturating_sub(count.high_water) as i64).max(0) as u64
    }

    /// Adds `words` (or with a negative count, takes them away) to what
    /// [`Self::otp_allocated_words`] reports, for an operation whose heap
    /// allocation on OTP differs from DREAM's.
    pub fn adjust_allocated_words(&mut self, words: i64) {
        if let Some(count) = self.allocation_count.as_mut() {
            count.before_gc += words;
        }
    }

    /// Counts the words allocated since the previous collection, on `young`
    /// and in the `overflow` this collection takes in, as one leaves
    /// `survivors` words on `young`.
    fn note_collected_allocation(&mut self, survivors: usize, overflow: Option<&OverflowScratch>) {
        let top = self.young_top;
        if let Some(count) = self.allocation_count.as_mut() {
            let from = count.recount_from.min(top);
            let spilled = overflow.map_or(&[][..], |ov| &ov.words[..]);
            let bins = &self.bins;
            let mut recount = LayoutRecount::default();
            recount.scan(&self.young[from..top], RecountSpace::Young(from), |id| {
                bins.is_writable(id)
            });
            recount.scan(spilled, RecountSpace::Overflow, |id| bins.is_writable(id));
            let delta = recount.delta;
            let fresh = top.saturating_sub(count.high_water) + spilled.len();
            count.before_gc += fresh as i64 + delta;
            count.high_water = survivors;
            count.recount_from = survivors;
        }
    }

    /// Resizes the heap block to `words`, which must hold its live data. Only a
    /// collection, which leaves no fragments, resizes the block.
    pub fn resize_young(&mut self, words: usize) {
        debug_assert!(words >= self.young_top);
        debug_assert_eq!(self.fragment_words, 0);
        self.young.resize(words.max(self.young_top), RawWord(0));
        self.young.shrink_to_fit();
    }

    /// The heap block size, `HEAP_SIZE`: `young` less its fragments.
    #[inline(always)]
    pub fn heap_block_words(&self) -> usize {
        self.young.len() - self.fragment_words
    }

    /// Words used in the heap block, `HTOP - HEAP_START`.
    #[inline(always)]
    pub fn heap_top_words(&self) -> usize {
        self.young_top.saturating_sub(self.fragment_words)
    }

    /// Free heap-block words below its last `reserved` words, which hold the stack
    /// (and any redzone) in OTP's layout.
    #[inline(always)]
    pub fn heap_free_words(&self, reserved: usize) -> usize {
        self.young
            .len()
            .saturating_sub(reserved)
            .saturating_sub(self.young_top)
    }

    /// Makes room for `words` at `young_top`: in the heap block when that many are
    /// free, otherwise in a new heap fragment (`HAlloc` falling back to
    /// `erts_heap_alloc`, erl_process.h and erl_message.c). The caller then bumps
    /// `young_top` by `words`.
    #[inline]
    pub fn reserve_young(&mut self, words: usize) {
        if self.heap_free_words(0) < words {
            cold_path();
            self.reserve_fragment(words);
        }
    }

    /// Bump-allocates `words` as [`Self::reserve_young`] places them, returning the
    /// first word's index.
    #[inline]
    pub fn alloc_young(&mut self, words: usize) -> usize {
        self.reserve_young(words);
        let idx = self.young_top;
        self.young_top += words;
        idx
    }

    /// Adds a heap fragment of `words` at `young_top` (`new_message_buffer`,
    /// erl_message.c), which the next collection absorbs. The caller then bumps
    /// `young_top` by `words`; the heap block keeps its free space.
    pub fn reserve_fragment(&mut self, words: usize) {
        let len = self.young.len() + words;
        self.young.resize(len, RawWord(0));
        self.fragment_words += words;
    }

    /// Makes a BIF's result, the words it built on the heap from `from` and the
    /// words it spilled into `overflow`, one heap fragment, where OTP's `HAlloc`
    /// puts a result that does not fit below the heap limit (`erts_heap_alloc`,
    /// erl_vm.h). The spill is copied to `young_top`. Each reference into it is
    /// redirected to the fragment: within the spill, in the objects the BIF
    /// allocated on the heap from `from`, and in `roots`. The next collection
    /// counts the fragment as young usage, as OTP's counts `MBUF_SIZE`.
    pub fn absorb_overflow(
        &mut self,
        overflow: OverflowScratch,
        from: usize,
        roots: &mut [RawWord],
    ) {
        // What the BIF built on the heap joins the fragment: OTP's single `HAlloc`
        // of the whole result does not fit, so none of it is on the heap. The
        // words stay where they are, below `young_top`.
        self.reserve_fragment(self.young_top - from);
        let base = self.young_top;
        let words = overflow.words.len();
        self.reserve_fragment(words);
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

    /// Marks the current young allocation point.
    #[must_use]
    pub fn young_mark(&self) -> YoungMark {
        YoungMark {
            top: self.young_top,
            len: self.young.len(),
            capacity: self.young.capacity(),
            fragment_words: self.fragment_words,
            otp: self.otp,
            bin_vheap_young: self.bin_vheap_young,
            needs_gc: self.needs_gc,
            gc_count: self.gc_count,
        }
    }

    /// Discards everything allocated on the young generation since `mark`, heap words
    /// and fragments alike, unless a collection has run since. Nothing may still refer
    /// to those words. Returns whether it rewound.
    pub fn rewind_young(&mut self, mark: YoungMark) -> bool {
        if self.gc_count != mark.gc_count {
            return false;
        }
        self.young_top = mark.top;
        self.young.truncate(mark.len);
        self.young.shrink_to(mark.capacity);
        self.fragment_words = mark.fragment_words;
        self.otp.rewind_young(mark.otp);
        self.bin_vheap_young = mark.bin_vheap_young;
        self.needs_gc = mark.needs_gc;
        true
    }

    /// Gives back the last `words` of the heap fragments, reserved for a message copy
    /// that turned out shorter, so the fragment holds only the copy.
    pub fn release_fragment_words(&mut self, words: usize) {
        let words = words
            .min(self.fragment_words)
            .min(self.young.len() - self.young_top);
        self.young.truncate(self.young.len() - words);
        self.fragment_words -= words;
    }

    /// Makes room for a `words`-word message copy as `erts_try_alloc_message_on_heap`
    /// (erl_message.c) places it: on the heap only when more than `words` are free
    /// below `reserved` (the receiver's stack and redzone, `HEAP_LIMIT`), otherwise
    /// in a heap fragment. The caller then bumps `young_top` by `words`.
    pub fn reserve_message(&mut self, words: usize, reserved: usize) {
        if words != 0 && self.heap_free_words(reserved) <= words {
            self.reserve_fragment(words);
        }
    }

    /// Places a message copy of `words` words, just materialized at `root`, as OTP
    /// would have placed OTP's own copy (`erts_try_alloc_message_on_heap`,
    /// erl_message.c). `otp_surplus` is the words OTP's copy takes beyond this one as
    /// the copy counted them, or `None` to measure them; `free_before` is the heap room
    /// below the receiver's stack the placement saw and `in_fragment` whether the copy
    /// went into a fragment.
    ///
    /// OTP sizes the copy by its objects (`size_object_litopt`), and some of DREAM's
    /// are smaller: a reference is two words to OTP's three, an off-heap binary two to
    /// its eight. A copy that fit only because it is smaller is counted as the fragment
    /// OTP's would have been, and the surplus is charged to the fragments or the heap
    /// block, so `total_heap_size`, `heap_size` and the collection a fragment asks for
    /// match. A copy that took less than the fragment reserved for it, as a slab
    /// holding words its root does not reach does, is placed by its own size.
    pub fn place_message_as_otp(
        &mut self,
        root: RawWord,
        words: usize,
        otp_surplus: Option<usize>,
        free_before: usize,
        in_fragment: bool,
    ) {
        // A measured copy can be smaller in OTP, and then charges no surplus, when it
        // holds one of the terms DREAM stores larger: an external fun decoded from the
        // external format (a heap closure here, its export entry's literal fun in OTP,
        // which a copy does not count); a bitstring of at most 64 bytes whose length is
        // not whole bytes, a sub-binary over a heap binary of its own bytes here and one
        // heap-bits object in OTP (see `otp-parity-gaps.md`); or a heap binary over 64
        // bytes, which only a rescued literal puts in a message (OTP's is off-heap,
        // eight words).
        let surplus = match otp_surplus {
            Some(surplus) => surplus,
            None => self.otp_copy_words(root).saturating_sub(words),
        };
        // OTP puts its copy on the heap when it fits strictly.
        let fits = free_before > words + surplus;
        match (in_fragment, fits) {
            (false, true) => self.charge_heap_surplus(surplus),
            // The copy sits at the heap top; counting it as a fragment gives the block
            // back the room OTP's would have kept.
            (false, false) => {
                self.reserve_fragment(words);
                self.charge_fragment_surplus(surplus);
            }
            // A fragment reserved for more than the copy took, which is shorter than
            // the room it started in, so it lies in the heap block.
            (true, true) => {
                self.release_fragment_words(words);
                self.charge_heap_surplus(surplus);
            }
            (true, false) => self.charge_fragment_surplus(surplus),
        }
    }

    #[inline(always)]
    pub fn young_used(&self) -> usize {
        self.young_top
    }

    /// The bump limit compiled code checks before also counting the stack: `young`'s
    /// end less [`S_RESERVED`].
    #[inline(always)]
    pub fn young_alloc_limit(&self) -> usize {
        self.young.len().saturating_sub(S_RESERVED)
    }

    /// Whether `need` more words leave fewer than [`S_RESERVED`] free between the heap
    /// top and a stack of `stack_words` (`emit_gc_test`, beam/jit/x86/instr_common.cpp).
    #[inline(always)]
    pub fn heap_lacks(&self, need: usize, stack_words: usize) -> bool {
        self.heap_free_words(stack_words + S_RESERVED) < need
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

    #[inline(always)]
    pub fn raw_bif_parts(&mut self) -> Option<RawBifParts<'_>> {
        let old = self.old.get(..self.old_top)?;
        Some(RawBifParts {
            young: &mut self.young,
            young_top: &mut self.young_top,
            old,
            lit: &self.lit,
            lit_version: self.lit.version(),
            bins: &mut self.bins,
            cold: &mut self.cold,
            bin_vheap_young: &mut self.bin_vheap_young,
            bin_vheap_limit: self.bin_vheap_limit,
            needs_gc: &mut self.needs_gc,
        })
    }

    #[inline(always)]
    pub fn with_heap_mut<R>(
        &mut self,
        f: impl FnOnce(&mut HeapMut<'_>) -> R,
    ) -> Option<(R, Option<OverflowScratch>)> {
        let old = self.old.get_mut(..self.old_top)?;
        let mut ctx = HeapMut {
            young: &mut self.young,
            young_top: self.young_top,
            old,
            lit: &self.lit,
            lit_version: self.lit.version(),
            bins: &mut self.bins,
            cold: &mut self.cold,
            bin_vheap_young: self.bin_vheap_young,
            bin_vheap_limit: self.bin_vheap_limit,
            needs_gc: self.needs_gc,
            overflow: None,
            lit_upgrade: None,
        };
        let out = f(&mut ctx);
        let overflow = ctx.overflow;
        let lit_upgrade = ctx.lit_upgrade;
        self.young_top = ctx.young_top;
        self.bin_vheap_young = ctx.bin_vheap_young;
        self.needs_gc = ctx.needs_gc;
        if let Some(lit) = lit_upgrade {
            self.adopt_literals(&lit);
        }
        Some((out, overflow))
    }

    /// Executes a multi-step bump allocation on `Young` guarded by Rust `1.100.0`
    /// `std::mem::DropGuard`: if the closure returns `None` or unwinds, `young_top`
    /// rolls back cleanly to its pre-transaction watermark.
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

    /// Appends an inline `HeapBin` literal (`<= 64` bytes) into the literal pool.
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

    /// Opens a turn read scope with an explicit `SPACE_DETACHED` (`0b11`) slab (e.g. an ETS entry).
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

    pub fn try_alloc_tuple(&mut self, elems: &[RawWord]) -> Option<RawWord> {
        let top = self.young_top;
        let end = top.checked_add(1 + elems.len())?;
        let slot = self.young.get_mut(top..end)?;
        slot[0] = RawWord::tuple_header(elems.len());
        slot[1..].copy_from_slice(elems);
        self.young_top = end;
        Some(RawWord::direct(TAG_TUPLE, SPACE_YOUNG, top))
    }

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

    /// 4-Phase Generational Cheney Copying Minor GC + `OverflowScratch` Mixed-DAG Promotion:
    ///
    /// - **Phase 1:** Relocates live roots from `from_young` (`idx >= mature_limit` -> `to_space`,
    ///   `idx < mature_limit` -> `Old`) using 1-word `TAG_FORWARD` (`0b110`) pointers and
    ///   materializes root-referenced `OverflowScratch` objects via `ov_forward`.
    /// - **Phase 2 & 3:** Iteratively scans `to_space` and newly promoted `Old` words until both
    ///   Cheney frontiers converge, relocating nested `Young` <-> `OverflowScratch` cycles/DAGs
    ///   with exact pointer-identity preservation and accurate `bin_vheap` accounting.
    /// - **Phase 4:** Sweeps unmarked `Young` off-heap binaries (`OriginAlloc<Binary>` freed)
    ///   and swaps `spare_young` into `young` with zero steady-state allocations.
    pub fn collect_minor(
        &mut self,
        roots: &mut [RawWord],
        overflow: Option<&OverflowScratch>,
    ) -> MinorGcStats {
        let young_words = self.young.len();
        self.collect_minor_sized(roots, 0..0, overflow, young_words)
    }

    /// [`Self::collect_minor`] into a young block of `young_words`, grown to hold
    /// every young survivor if it is smaller. `roots[uncharged]` are the unread
    /// messages of an off-heap message queue, whose magic references charge nothing.
    pub fn collect_minor_sized(
        &mut self,
        roots: &mut [RawWord],
        uncharged: Range<usize>,
        overflow: Option<&OverflowScratch>,
        young_words: usize,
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
        let mut old_scan: usize = self.old_top;
        let mature_limit = self.young_mature_limit;

        let mut ov_forward: ProcWordVec = match overflow {
            Some(ov) => alloc_zeroed_proc_vec(ov.words.len()),
            None => Vec::new_in(OriginAlloc::new()),
        };

        let mut stats = MinorGcStats::default();
        let mut surviving_vheap_young: usize = 0;

        // An off-heap queue's unread messages are outside OTP's heap, so its sweep
        // never sees them. They survive the collection, and the magic references
        // they alone hold charge nothing until a collection after their receive.
        let mut young_scan: usize = 0;
        let mut kept_top: usize = 0;
        // What OTP's layout of the young survivors takes beyond theirs.
        let mut kept_otp_extra: usize = 0;
        for uncharged_pass in [false, true] {
            // Phase 1: Relocate root set.
            for (index, root) in roots.iter_mut().enumerate() {
                if uncharged.contains(&index) != uncharged_pass {
                    continue;
                }
                *root = relocate_one(
                    *root,
                    &mut self.young[..self.young_top],
                    mature_limit,
                    &mut to_space,
                    &mut to_top,
                    &mut self.old,
                    &mut self.old_top,
                    overflow,
                    &mut ov_forward,
                    &mut stats,
                );
            }

            // Phases 2 & 3: Cheney transitive scan over `to_space` and newly tenured `Old`.
            while young_scan < to_top || old_scan < self.old_top {
                while young_scan < to_top {
                    let w0 = to_space[young_scan];
                    if (w0.0 & TAG_MASK) != TAG_HEADER {
                        let h = to_space[young_scan];
                        to_space[young_scan] = relocate_one(
                            h,
                            &mut self.young[..self.young_top],
                            mature_limit,
                            &mut to_space,
                            &mut to_top,
                            &mut self.old,
                            &mut self.old_top,
                            overflow,
                            &mut ov_forward,
                            &mut stats,
                        );
                        let t = to_space[young_scan + 1];
                        to_space[young_scan + 1] = relocate_one(
                            t,
                            &mut self.young[..self.young_top],
                            mature_limit,
                            &mut to_space,
                            &mut to_top,
                            &mut self.old,
                            &mut self.old_top,
                            overflow,
                            &mut ov_forward,
                            &mut stats,
                        );
                        young_scan += 2;
                    } else {
                        let layout = decode_header_layout(w0.0)
                            .expect("valid heap header at object boundary in to_space");
                        if !uncharged_pass {
                            kept_otp_extra += otp_extra_words(w0.0) as usize;
                        }
                        if layout.marks_refc_bin {
                            let byte_len = RawWord::header_payload(w0.0);
                            let bin_id = to_space[young_scan + 1].0 as u32;
                            let charge = vheap_charge(self.bins.mark_young(bin_id, byte_len));
                            if !self.bins.defers_charge(bin_id, uncharged_pass) {
                                surviving_vheap_young =
                                    surviving_vheap_young.saturating_add(charge);
                            }
                        } else if track_cold
                            && let Some((slot, generation)) =
                                cold_handle_key(&to_space[young_scan..])
                        {
                            self.cold.mark_young(slot, generation);
                            if !uncharged_pass {
                                surviving_vheap_young = surviving_vheap_young.saturating_add(
                                    vheap_charge(self.cold.orig_size(slot, generation)),
                                );
                            }
                        }
                        for off in layout.traced_start..layout.traced_end {
                            let child = to_space[young_scan + off];
                            to_space[young_scan + off] = relocate_one(
                                child,
                                &mut self.young[..self.young_top],
                                mature_limit,
                                &mut to_space,
                                &mut to_top,
                                &mut self.old,
                                &mut self.old_top,
                                overflow,
                                &mut ov_forward,
                                &mut stats,
                            );
                        }
                        young_scan += layout.total_words;
                    }
                }

                while old_scan < self.old_top {
                    let w0 = self.old[old_scan];
                    if (w0.0 & TAG_MASK) != TAG_HEADER {
                        let h = self.old[old_scan];
                        self.old[old_scan] = relocate_one(
                            h,
                            &mut self.young[..self.young_top],
                            mature_limit,
                            &mut to_space,
                            &mut to_top,
                            &mut self.old,
                            &mut self.old_top,
                            overflow,
                            &mut ov_forward,
                            &mut stats,
                        );
                        let t = self.old[old_scan + 1];
                        self.old[old_scan + 1] = relocate_one(
                            t,
                            &mut self.young[..self.young_top],
                            mature_limit,
                            &mut to_space,
                            &mut to_top,
                            &mut self.old,
                            &mut self.old_top,
                            overflow,
                            &mut ov_forward,
                            &mut stats,
                        );
                        old_scan += 2;
                    } else {
                        let layout = decode_header_layout(w0.0)
                            .expect("valid heap header at object boundary in old_space");
                        if layout.marks_refc_bin {
                            let byte_len = RawWord::header_payload(w0.0);
                            let bin_id = self.old[old_scan + 1].0 as u32;
                            if let Some(charge) = self.bins.mark_promoted_old(bin_id, byte_len)
                                && !self.bins.defers_charge(bin_id, uncharged_pass)
                            {
                                self.bin_vheap_old =
                                    self.bin_vheap_old.saturating_add(vheap_charge(charge));
                            }
                        } else if track_cold
                            && let Some((slot, generation)) = cold_handle_key(&self.old[old_scan..])
                        {
                            self.cold.mark_promoted_old(slot, generation);
                            if !uncharged_pass {
                                self.bin_vheap_old = self.bin_vheap_old.saturating_add(
                                    vheap_charge(self.cold.orig_size(slot, generation)),
                                );
                            }
                        }
                        for off in layout.traced_start..layout.traced_end {
                            let child = self.old[old_scan + off];
                            self.old[old_scan + off] = relocate_one(
                                child,
                                &mut self.young[..self.young_top],
                                mature_limit,
                                &mut to_space,
                                &mut to_top,
                                &mut self.old,
                                &mut self.old_top,
                                overflow,
                                &mut ov_forward,
                                &mut stats,
                            );
                        }
                        if !uncharged_pass {
                            self.otp.promote(w0.0);
                        }
                        old_scan += layout.total_words;
                    }
                }
            }
            if !uncharged_pass {
                kept_top = to_top;
            }
        }

        // Phase 4: Off-heap binary and cold-handle sweep & semi-space flip.
        stats.swept_offheap_bins = self.bins.sweep_unmarked_young();
        stats.swept_cold_handles = self.cold.sweep_unmarked_young();
        stats.surviving_bin_vheap_young = surviving_vheap_young;

        self.bin_vheap_young = surviving_vheap_young;
        self.needs_gc = self.bin_vheap_young > self.bin_vheap_limit;
        self.note_collected_allocation(to_top, overflow);
        self.spare_young = core::mem::replace(&mut self.young, to_space);
        self.young_top = to_top;
        self.fragment_words = 0;
        // What only an off-heap queue's unread messages reach is OTP's message
        // fragments, not heap data, so the next minor collection keeps it young.
        self.young_mature_limit = kept_top;
        self.otp.collected(false, kept_otp_extra);
        self.queued.clear();
        self.minor_gc_count = self.minor_gc_count.saturating_add(1);
        self.gc_count = self.gc_count.wrapping_add(1);

        stats
    }

    /// Full / Major Cheney collection (`erlang:garbage_collect/0`, `erlang:hibernate/3`):
    /// evacuates all reachable `Young`, `Old`, and `OverflowScratch` objects into a single
    /// compacted `SPACE_YOUNG` buffer, sweeps ALL unmarked off-heap binaries (including ones
    /// previously promoted to `Old`), and optionally shrinks slab capacities to live size.
    pub fn collect_full(
        &mut self,
        roots: &mut [RawWord],
        overflow: Option<&OverflowScratch>,
        shrink_to_live: bool,
    ) -> MinorGcStats {
        let block = if shrink_to_live {
            FullSweepBlock::Live { extra_words: 0 }
        } else {
            FullSweepBlock::Words(self.young.len())
        };
        self.collect_full_with(roots, 0..0, overflow, block)
    }

    /// A full sweep into a young block of `young_words`, grown to hold every
    /// survivor if it is smaller. `roots[uncharged]` are as in
    /// [`Self::collect_minor_sized`].
    pub fn collect_full_sized(
        &mut self,
        roots: &mut [RawWord],
        uncharged: Range<usize>,
        overflow: Option<&OverflowScratch>,
        young_words: usize,
    ) -> MinorGcStats {
        self.collect_full_with(
            roots,
            uncharged,
            overflow,
            FullSweepBlock::Words(young_words),
        )
    }

    /// A full sweep into a block of exactly the live data plus `extra_words`, as
    /// hibernation compacts the heap (`garbage_collect_hibernate`, erl_gc.c).
    pub fn collect_hibernate(
        &mut self,
        roots: &mut [RawWord],
        uncharged: Range<usize>,
        overflow: Option<&OverflowScratch>,
        extra_words: usize,
    ) -> MinorGcStats {
        self.collect_full_with(
            roots,
            uncharged,
            overflow,
            FullSweepBlock::Live { extra_words },
        )
    }

    fn collect_full_with(
        &mut self,
        roots: &mut [RawWord],
        uncharged: Range<usize>,
        overflow: Option<&OverflowScratch>,
        block: FullSweepBlock,
    ) -> MinorGcStats {
        self.bins.reset_all_marks_for_full_gc();
        self.cold.reset_all_marks_for_full_gc();
        let track_cold = !self.cold.is_empty();

        let ov_words = overflow.map_or(0, |ov| ov.words.len());
        let init_cap = match block {
            FullSweepBlock::Live { .. } => roots.len() * 4 + 16,
            FullSweepBlock::Words(words) => words.max(self.young_top + self.old_top + ov_words),
        };
        let mut to_space: ProcWordVec = Vec::with_capacity_in(init_cap, OriginAlloc::new());
        to_space.resize(init_cap, RawWord(0));
        let mut to_top: usize = 0;

        let mut ov_forward: ProcWordVec = match overflow {
            Some(ov) => alloc_zeroed_proc_vec(ov.words.len()),
            None => Vec::new_in(OriginAlloc::new()),
        };

        let mut stats = MinorGcStats::default();
        let mut surviving_vheap_young: usize = 0;

        // As in a minor collection, an off-heap queue's unread messages charge none of
        // the magic references only they hold.
        let mut scan: usize = 0;
        let mut kept_top: usize = 0;
        // What OTP's layout of the survivors takes beyond theirs.
        let mut kept_otp_extra: usize = 0;
        for uncharged_pass in [false, true] {
            for (index, root) in roots.iter_mut().enumerate() {
                if uncharged.contains(&index) != uncharged_pass {
                    continue;
                }
                *root = relocate_full_one(
                    *root,
                    &mut self.young[..self.young_top],
                    &mut self.old[..self.old_top],
                    &mut to_space,
                    &mut to_top,
                    overflow,
                    &mut ov_forward,
                    &mut stats,
                );
            }

            while scan < to_top {
                let w0 = to_space[scan];
                if (w0.0 & TAG_MASK) != TAG_HEADER {
                    let h = to_space[scan];
                    to_space[scan] = relocate_full_one(
                        h,
                        &mut self.young[..self.young_top],
                        &mut self.old[..self.old_top],
                        &mut to_space,
                        &mut to_top,
                        overflow,
                        &mut ov_forward,
                        &mut stats,
                    );
                    let t = to_space[scan + 1];
                    to_space[scan + 1] = relocate_full_one(
                        t,
                        &mut self.young[..self.young_top],
                        &mut self.old[..self.old_top],
                        &mut to_space,
                        &mut to_top,
                        overflow,
                        &mut ov_forward,
                        &mut stats,
                    );
                    scan += 2;
                } else {
                    let layout = decode_header_layout(w0.0)
                        .expect("valid heap header at object boundary in full GC to_space");
                    if !uncharged_pass {
                        kept_otp_extra += otp_extra_words(w0.0) as usize;
                    }
                    if layout.marks_refc_bin {
                        let byte_len = RawWord::header_payload(w0.0);
                        let bin_id = to_space[scan + 1].0 as u32;
                        let charge = vheap_charge(self.bins.mark_young(bin_id, byte_len));
                        if !self.bins.defers_charge(bin_id, uncharged_pass) {
                            surviving_vheap_young = surviving_vheap_young.saturating_add(charge);
                        }
                    } else if track_cold
                        && let Some((slot, generation)) = cold_handle_key(&to_space[scan..])
                    {
                        self.cold.mark_young(slot, generation);
                        if !uncharged_pass {
                            surviving_vheap_young = surviving_vheap_young.saturating_add(
                                vheap_charge(self.cold.orig_size(slot, generation)),
                            );
                        }
                    }
                    for off in layout.traced_start..layout.traced_end {
                        let child = to_space[scan + off];
                        to_space[scan + off] = relocate_full_one(
                            child,
                            &mut self.young[..self.young_top],
                            &mut self.old[..self.old_top],
                            &mut to_space,
                            &mut to_top,
                            overflow,
                            &mut ov_forward,
                            &mut stats,
                        );
                    }
                    scan += layout.total_words;
                }
            }
            if !uncharged_pass {
                kept_top = to_top;
            }
        }

        stats.swept_offheap_bins = self.bins.sweep_unmarked_young();
        stats.swept_cold_handles = self.cold.sweep_unmarked_young();
        stats.surviving_bin_vheap_young = surviving_vheap_young;

        if let FullSweepBlock::Live { extra_words } = block {
            to_space.resize(to_top + extra_words, RawWord(0));
            to_space.shrink_to_fit();
            self.spare_young.clear();
            self.spare_young.resize(16, RawWord(0));
            self.spare_young.shrink_to_fit();
        }
        // A full sweep leaves no old generation (`major_collection` frees it).
        self.old.clear();
        self.old.shrink_to_fit();

        self.note_collected_allocation(to_top, overflow);
        self.young = to_space;
        self.young_top = to_top;
        self.fragment_words = 0;
        // Every survivor of a full sweep is mature: the next minor collection
        // promotes it (`p->high_water = HEAP_TOP(p)` in erl_gc.c `major_collection`).
        // An off-heap queue's unread messages are OTP's fragments, not heap data.
        self.young_mature_limit = kept_top;
        self.otp.collected(true, kept_otp_extra);
        self.queued.clear();
        self.old_top = 0;
        self.bin_vheap_young = surviving_vheap_young;
        self.bin_vheap_old = 0;
        self.needs_gc = false;
        // A full sweep restarts the generational count (`GEN_GCS(p) = 0` in erl_gc.c).
        self.minor_gc_count = 0;
        self.gc_count = self.gc_count.wrapping_add(1);
        stats
    }

    /// Copies an arbitrary term DAG from `sender` into `self` (`receiver`), preserving
    /// DAG sharing, keeping shared `Literal` pointers zero-copy when literal pools match,
    /// and sharing off-heap binaries zero-copy via `Arc<TrackedBinBox>`.
    pub fn copy_term_from(&mut self, sender: &mut RegionOwner, root: RawWord) -> RawWord {
        if !root.is_direct_ptr() {
            return root;
        }
        let share_literals = self.lit.ptr_eq(&sender.lit);
        let mut memo: HashMap<u64, RawWord> = HashMap::new();
        copy_dag_rec(self, sender, root, share_literals, &mut memo)
    }
}

#[allow(clippy::too_many_arguments)]
fn relocate_one(
    word: RawWord,
    from_young: &mut [RawWord],
    mature_limit: usize,
    to_space: &mut ProcWordVec,
    to_top: &mut usize,
    old_space: &mut ProcWordVec,
    old_top: &mut usize,
    overflow: Option<&OverflowScratch>,
    ov_forward: &mut [RawWord],
    stats: &mut MinorGcStats,
) -> RawWord {
    if word.is_direct_ptr() {
        let ptr_tag = word.tag();
        if word.ptr_space() != SPACE_YOUNG {
            return word;
        }
        let from_idx = word.ptr_index();
        let w0 = from_young[from_idx];
        // 1-word `TAG_FORWARD = 0b110` check (`(w0 & 7) == 6`).
        if let Some((dst_space, dst_idx)) = w0.as_forward() {
            return RawWord::direct(ptr_tag, dst_space, dst_idx);
        }
        let obj_len = if ptr_tag == TAG_CONS {
            2
        } else {
            decode_header_layout(w0.0)
                .expect("valid header in from_young")
                .total_words
        };
        if from_idx < mature_limit {
            ensure_proc_vec_space(old_space, *old_top, obj_len);
            let dst_idx = *old_top;
            old_space[dst_idx..dst_idx + obj_len]
                .copy_from_slice(&from_young[from_idx..from_idx + obj_len]);
            *old_top = dst_idx + obj_len;
            from_young[from_idx] = RawWord::forward(SPACE_OLD, dst_idx);
            stats.promoted_old_words += obj_len;
            RawWord::direct(ptr_tag, SPACE_OLD, dst_idx)
        } else {
            ensure_proc_vec_space(to_space, *to_top, obj_len);
            let dst_idx = *to_top;
            to_space[dst_idx..dst_idx + obj_len]
                .copy_from_slice(&from_young[from_idx..from_idx + obj_len]);
            *to_top = dst_idx + obj_len;
            from_young[from_idx] = RawWord::forward(SPACE_YOUNG, dst_idx);
            stats.copied_young_words += obj_len;
            RawWord::direct(ptr_tag, SPACE_YOUNG, dst_idx)
        }
    } else if let Some((orig_ptr_tag, ov_idx)) = word.as_overflow_ref() {
        cold_path();
        if ov_forward[ov_idx].0 != 0 {
            return ov_forward[ov_idx];
        }
        let ov = overflow.expect("TAG_OVERFLOW word requires OverflowScratch");
        let w0 = ov.words[ov_idx];
        let obj_len = if orig_ptr_tag == TAG_CONS {
            2
        } else {
            decode_header_layout(w0.0)
                .expect("valid header in OverflowScratch")
                .total_words
        };
        ensure_proc_vec_space(to_space, *to_top, obj_len);
        let dst_idx = *to_top;
        to_space[dst_idx..dst_idx + obj_len].copy_from_slice(&ov.words[ov_idx..ov_idx + obj_len]);
        *to_top = dst_idx + obj_len;
        let materialized = RawWord::direct(orig_ptr_tag, SPACE_YOUNG, dst_idx);
        ov_forward[ov_idx] = materialized;
        stats.materialized_overflow_words += obj_len;
        materialized
    } else {
        word
    }
}

#[allow(clippy::too_many_arguments)]
fn relocate_full_one(
    word: RawWord,
    from_young: &mut [RawWord],
    from_old: &mut [RawWord],
    to_space: &mut ProcWordVec,
    to_top: &mut usize,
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
        let w0 = src_slice[from_idx];
        if let Some((dst_space, dst_idx)) = w0.as_forward() {
            return RawWord::direct(ptr_tag, dst_space, dst_idx);
        }
        let obj_len = if ptr_tag == TAG_CONS {
            2
        } else {
            decode_header_layout(w0.0)
                .expect("valid header in full GC source")
                .total_words
        };
        ensure_proc_vec_space(to_space, *to_top, obj_len);
        let dst_idx = *to_top;
        to_space[dst_idx..dst_idx + obj_len]
            .copy_from_slice(&src_slice[from_idx..from_idx + obj_len]);
        *to_top = dst_idx + obj_len;
        src_slice[from_idx] = RawWord::forward(SPACE_YOUNG, dst_idx);
        stats.copied_young_words += obj_len;
        RawWord::direct(ptr_tag, SPACE_YOUNG, dst_idx)
    } else if let Some((orig_ptr_tag, ov_idx)) = word.as_overflow_ref() {
        cold_path();
        if ov_forward[ov_idx].0 != 0 {
            return ov_forward[ov_idx];
        }
        let ov = overflow.expect("TAG_OVERFLOW word requires OverflowScratch");
        let w0 = ov.words[ov_idx];
        let obj_len = if orig_ptr_tag == TAG_CONS {
            2
        } else {
            decode_header_layout(w0.0)
                .expect("valid header in OverflowScratch")
                .total_words
        };
        ensure_proc_vec_space(to_space, *to_top, obj_len);
        let dst_idx = *to_top;
        to_space[dst_idx..dst_idx + obj_len].copy_from_slice(&ov.words[ov_idx..ov_idx + obj_len]);
        *to_top = dst_idx + obj_len;
        let materialized = RawWord::direct(orig_ptr_tag, SPACE_YOUNG, dst_idx);
        ov_forward[ov_idx] = materialized;
        stats.materialized_overflow_words += obj_len;
        materialized
    } else {
        word
    }
}

#[inline(always)]
pub fn ensure_proc_vec_space(buf: &mut ProcWordVec, top: usize, add: usize) {
    let needed = top + add;
    if needed > buf.len() {
        cold_path();
        let new_cap = (buf.len().saturating_mul(2)).max(needed).max(32);
        buf.resize(new_cap, RawWord(0));
    }
}

fn copy_dag_rec(
    dst: &mut RegionOwner,
    src: &mut RegionOwner,
    word: RawWord,
    share_literals: bool,
    memo: &mut HashMap<u64, RawWord>,
) -> RawWord {
    if !word.is_direct_ptr() {
        return word;
    }
    if share_literals && word.ptr_space() == SPACE_LITERAL {
        return word;
    }
    if let Some(&cached) = memo.get(&word.0) {
        return cached;
    }
    let ptr_tag = word.tag();

    if ptr_tag == TAG_CONS {
        let (h, t) = read_src_pair(src, word);
        let h2 = copy_dag_rec(dst, src, h, share_literals, memo);
        let t2 = copy_dag_rec(dst, src, t, share_literals, memo);
        let dst_idx = dst.alloc_young(2);
        dst.young[dst_idx] = h2;
        dst.young[dst_idx + 1] = t2;
        let out = RawWord::direct(TAG_CONS, SPACE_YOUNG, dst_idx);
        memo.insert(word.0, out);
        return out;
    }

    let hdr = read_src_word(src, word, 0);
    let layout = decode_header_layout(hdr.0).expect("valid source header in copy_dag_rec");
    if layout.marks_refc_bin {
        let byte_len = RawWord::header_payload(hdr.0);
        let src_bin_id = read_src_word(src, word, 1).0 as u32;
        let shared = src
            .bins
            .freeze_to_shared(src_bin_id, byte_len)
            .expect("valid source off-heap binary");
        let dst_bin_id = dst.bins.alloc_shared_arc(shared);
        dst.note_refc_bin_young(byte_len);
        let dst_idx = dst.alloc_young(2);
        dst.young[dst_idx] = hdr;
        dst.young[dst_idx + 1] = RawWord(dst_bin_id as u64);
        let out = RawWord::direct(ptr_tag, SPACE_YOUNG, dst_idx);
        memo.insert(word.0, out);
        return out;
    }
    if layout.total_words == 2
        && let Some((slot, generation)) = cold_handle_key(&[hdr, read_src_word(src, word, 1)])
    {
        for cold in src.cold.carriers(slot, generation) {
            dst.cold.insert_clone(cold);
        }
    }

    let mut scratch_words: ProcWordVec =
        Vec::with_capacity_in(layout.total_words, OriginAlloc::new());
    for off in 0..layout.total_words {
        let w = read_src_word(src, word, off);
        if off >= layout.traced_start && off < layout.traced_end {
            scratch_words.push(copy_dag_rec(dst, src, w, share_literals, memo));
        } else {
            scratch_words.push(w);
        }
    }
    let dst_idx = dst.alloc_young(layout.total_words);
    dst.young[dst_idx..dst_idx + layout.total_words].copy_from_slice(&scratch_words);
    let out = RawWord::direct(ptr_tag, SPACE_YOUNG, dst_idx);
    memo.insert(word.0, out);
    out
}

fn read_src_word(src: &RegionOwner, ptr: RawWord, offset: usize) -> RawWord {
    let idx = ptr.ptr_index() + offset;
    match ptr.ptr_space() {
        SPACE_YOUNG => src.young[idx],
        SPACE_OLD => src.old[idx],
        SPACE_LITERAL => src.lit[idx],
        _ => unreachable!(),
    }
}

fn read_src_pair(src: &RegionOwner, ptr: RawWord) -> (RawWord, RawWord) {
    (read_src_word(src, ptr, 0), read_src_word(src, ptr, 1))
}

#[cfg(test)]
mod tests {
    use super::*;
    use dreamvm_core_word::{ATOM_OK, TAG_OVERFLOW};
    use std::collections::HashSet;
    use std::rc::Rc;

    #[test]
    fn gc_cost_follows_otp_floor_and_ceiling() {
        assert_eq!(gc_cost(0, 0), 1);
        assert_eq!(gc_cost(100, 100), 11);
        assert_eq!(gc_cost(2_000_273, 0), 200_027);
        assert_eq!(gc_cost(usize::MAX, usize::MAX), i32::MAX as u32);
    }

    fn recount_delta(words: &[RawWord], space: RecountSpace) -> i64 {
        let mut recount = LayoutRecount::default();
        recount.scan(words, space, |_| false);
        recount.delta
    }

    #[test]
    fn binaries_recount_in_otp_layout() {
        // A 1-byte heap binary is 2 DREAM words and 3 OTP ones; a cons cell
        // between objects counts the same on both.
        let one_byte = [RawWord::heap_bin_header(1), RawWord(7)];
        assert_eq!(recount_delta(&one_byte, RecountSpace::Overflow), 1);
        let with_cons = [
            RawWord::nil(),
            RawWord::nil(),
            RawWord::heap_bin_header(9),
            RawWord(0),
            RawWord(0),
        ];
        assert_eq!(recount_delta(&with_cons, RecountSpace::Overflow), 4 - 3);
        // A refc binary is a `BinRef` and an `ErlSubBits` on OTP.
        let refc = [RawWord::refc_bin_header(100), RawWord(0)];
        assert_eq!(recount_delta(&refc, RecountSpace::Overflow), 8 - 2);
        // `<<N:3>>`: a 1-byte binary and a 3-bit sub-binary over it, one OTP
        // bitstring of 3 words.
        let built = [
            RawWord::heap_bin_header(1),
            RawWord(0),
            RawWord::sub_bin_header(3, 0),
            RawWord::direct(TAG_BOXED, SPACE_YOUNG, 40),
            RawWord(0),
            RawWord(0),
        ];
        assert_eq!(recount_delta(&built, RecountSpace::Young(40)), 3 - 6);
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
}
