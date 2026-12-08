//! Zero-`ColdSlot` BEAM binary hierarchy:
//! - Inline `HeapBin` (`<= 64B`, packed via Rust `1.88` `[u8]::as_chunks::<8>()`),
//! - Off-heap `RefcBin` (`Arc<TrackedBinBox>` tracked by `OriginAlloc<Binary>`),
//! - Uniquely-owned `WritableBin` (`Vec<u8, OriginAlloc<Binary>>`) with amortized `O(1)`
//!   in-place `bs_append`, and
//! - 4-word zero-copy `SubBin` bit/byte windows, including **Rust `1.98` `[u8]::subslice_range`**
//!   for 100% `#![forbid(unsafe_code)]` zero-`unsafe` borrowed slice windowing!

use core::hint::cold_path;
use std::sync::Arc;

use dreamvm_core_word::{
    BrandWord, HDR_HEAP_BIN, HDR_MATCH_CTX, HDR_REFC_BIN, HDR_SUB_BIN, HDR_SUBTAG_MASK, RawWord,
    SPACE_LITERAL, SPACE_OLD, SPACE_YOUNG, TAG_BOXED, TAG_MASK, TAG_OVERFLOW,
};

use crate::cold_resources::ColdHandleId;
use crate::origin_alloc::{OriginAlloc, Processes};
use crate::region::{
    BinBacking, HeapErr, HeapMut, OffHeapBinTable, TrackedBinBox, TrackedBinVec, TurnRead,
    alloc_tracked_bin_box, pack_bytes_le_into_slice, try_alloc_tracked_bin_box,
};

pub const ON_HEAP_BIN_LIMIT: usize = 64;

/// Packs `bytes` into `RawWord` slots in big-endian word order using `[u8]::as_chunks::<8>()`.
///
/// Output rules:
/// - Writes at most `dst.len()` words; if `dst.len() < bytes.len().div_ceil(8)`, trailing input
///   bytes beyond `dst.len() * 8` are silently truncated.
/// - If `bytes.len()` is not a multiple of 8 and the final word slot exists in `dst`, its
///   trailing low bytes are zero-padded.
/// - Any trailing words in `dst` beyond `bytes.len().div_ceil(8)` are left untouched.
#[inline(always)]
pub fn pack_bytes_be_into_slice(dst: &mut [RawWord], bytes: &[u8]) {
    let (chunks, rem) = bytes.as_chunks::<8>();
    for (slot, chunk) in dst.iter_mut().zip(chunks.iter()) {
        *slot = RawWord(u64::from_be_bytes(*chunk));
    }
    if !rem.is_empty() {
        let mut tail = [0u8; 8];
        tail[..rem.len()].copy_from_slice(rem);
        if let Some(last) = dst.get_mut(chunks.len()) {
            *last = RawWord(u64::from_be_bytes(tail));
        }
    }
}

/// Byte-slice view returned by binary readers (`#![forbid(unsafe_code)]`):
/// - [`Self::Borrowed`]: zero-copy slice into an off-heap `RefcBin`/`WritableBin`.
/// - [`Self::Inline`]: stack-unpacked slice of at most [`ON_HEAP_BIN_LIMIT`] (`64`) bytes;
///   callers constructing `Inline` directly must maintain `usize::from(len) <= ON_HEAP_BIN_LIMIT`.
/// - [`Self::Owned`]: bytes copied to the Rust heap, for a slice exceeding
///   [`ON_HEAP_BIN_LIMIT`] bytes of a literal `HeapBin` or of a bit-shifted window.
pub enum BinView<'a> {
    Borrowed(&'a [u8]),
    Inline {
        buf: [u8; ON_HEAP_BIN_LIMIT],
        len: u8,
    },
    Owned(Vec<u8>),
}

impl<'a> BinView<'a> {
    #[inline(always)]
    pub fn as_slice(&self) -> &[u8] {
        match self {
            Self::Borrowed(s) => s,
            Self::Inline { buf, len } => {
                debug_assert!(usize::from(*len) <= ON_HEAP_BIN_LIMIT);
                &buf[..(*len as usize)]
            }
            Self::Owned(v) => v.as_slice(),
        }
    }

    #[inline]
    #[must_use]
    pub fn into_vec(self) -> Vec<u8> {
        match self {
            Self::Owned(v) => v,
            other => other.as_slice().to_vec(),
        }
    }
}

/// Checks the thread's active isolate binary quota (if any) before allocating an off-heap
/// binary of `byte_len` bytes, returning `Err(HeapErr::SystemLimit)` on quota refusal.
#[inline]
pub fn check_offheap_binary_quota(byte_len: usize) -> Result<(), HeapErr> {
    if let Some(allowed) =
        crate::quota::with_current_isolate_quota(|q| q.enforce_binary_bytes(byte_len))
        && !allowed
    {
        return Err(HeapErr::SystemLimit);
    }
    Ok(())
}

/// Fallible counterpart to [`alloc_binary_raw`]. [`HeapErr::SystemLimit`] when the isolate
/// quota or the allocator has no room for the bytes or the term that names them.
pub fn try_alloc_binary_raw(heap: &mut HeapMut<'_>, bytes: &[u8]) -> Result<RawWord, HeapErr> {
    if bytes.len() <= ON_HEAP_BIN_LIMIT {
        if !heap.try_reserve_words(1 + bytes.len().div_ceil(8)) {
            return Err(HeapErr::SystemLimit);
        }
        return Ok(alloc_binary_raw(heap, bytes));
    }
    admit_offheap_binary(heap, bytes.len(), 2)?;
    let shared = try_alloc_tracked_bin_box(bytes).ok_or(HeapErr::SystemLimit)?;
    Ok(alloc_shared_refc_bin_raw(heap, Arc::new(shared)))
}

/// Reserves `words` heap words, the isolate quota for an off-heap binary of `byte_len` bytes,
/// and its table slot.
fn admit_offheap_binary(
    heap: &mut HeapMut<'_>,
    byte_len: usize,
    words: usize,
) -> Result<(), HeapErr> {
    // First, while no other reservation is pending: see `try_reserve_overflow`.
    if !heap.try_reserve_words(words) {
        return Err(HeapErr::SystemLimit);
    }
    check_offheap_binary_quota(byte_len)?;
    // The buffer's reservation is pending, and a reservation asks only for what exceeds the
    // pending bytes, so the table's growth is checked as an addition to the buffer.
    let growth = heap.bins.growth_bytes();
    if growth > 0
        && let Some(false) = crate::quota::with_current_isolate_quota(|quota| {
            quota.check_total_bytes(byte_len.saturating_add(growth))
        })
    {
        return Err(HeapErr::SystemLimit);
    }
    if !heap.bins.try_reserve_slot() {
        return Err(HeapErr::SystemLimit);
    }
    Ok(())
}

/// Words of the largest inline result, a 64-byte heap binary: its header and eight data words.
const INLINE_BIN_WORDS: usize = 1 + ON_HEAP_BIN_LIMIT / 8;

/// Allocates a binary of at most `capacity` bytes whose contents `fill` writes in place, and
/// returns it holding the `fill`-reported prefix.
///
/// Every allocation that can fail happens *before* `fill` runs: the isolate quota for the
/// `capacity` buffer and for any growth of the off-heap table, the buffer, a table slot, and
/// the heap words of the result plus `extra_words` for terms the caller builds around it. A
/// caller that consumes input to produce the bytes (a `read` from a descriptor, a drain of a
/// queue) therefore never loses it to a refusal: on `Err` `fill` has not been called, and
/// after it nothing can fail. `fill` receives `capacity` zeroed bytes and returns how many it
/// wrote; the result is never longer than `capacity`.
///
/// A buffer written in part is copied to exactly the written size, as in the pinned OTP. Only
/// when that copy cannot be allocated does the whole buffer stay behind a sub-binary of the
/// written prefix.
pub fn try_alloc_binary_filled(
    heap: &mut HeapMut<'_>,
    capacity: usize,
    extra_words: usize,
    fill: impl FnOnce(&mut [u8]) -> usize,
) -> Result<RawWord, HeapErr> {
    let words = INLINE_BIN_WORDS.saturating_add(extra_words);
    if capacity <= ON_HEAP_BIN_LIMIT {
        if !heap.try_reserve_words(words) {
            return Err(HeapErr::SystemLimit);
        }
        let mut inline = [0u8; ON_HEAP_BIN_LIMIT];
        let written = fill(&mut inline[..capacity]).min(capacity);
        return Ok(alloc_binary_raw(heap, &inline[..written]));
    }
    admit_offheap_binary(heap, capacity, words)?;
    let mut shared = Arc::new(TrackedBinBox::try_zeroed(capacity).ok_or(HeapErr::SystemLimit)?);
    let buffer = Arc::get_mut(&mut shared).and_then(TrackedBinBox::owned_bytes_mut);
    let written = fill(buffer.expect("a fresh owned buffer")).min(capacity);
    if written <= ON_HEAP_BIN_LIMIT {
        return Ok(alloc_binary_raw(heap, &shared[..written]));
    }
    if written == capacity {
        return Ok(alloc_shared_refc_bin_raw(heap, shared));
    }
    // Replacing the box in place keeps the `Arc` allocation and cannot fail beyond the copy.
    if let Some(exact) = try_alloc_tracked_bin_box(&shared[..written])
        && let Some(slot) = Arc::get_mut(&mut shared)
    {
        *slot = exact;
        return Ok(alloc_shared_refc_bin_raw(heap, shared));
    }
    let whole = alloc_shared_refc_bin_raw(heap, shared);
    alloc_sub_bin_raw(heap, 0, 0, whole, 0, written)
}

/// Allocates a binary from `bytes`: inline `HeapBin` when `<= 64B`, or shared `RefcBin`
/// (`Arc<TrackedBinBox>` under `OriginAlloc<Binary>`) when `> 64B`.
pub fn alloc_binary_raw(heap: &mut HeapMut<'_>, bytes: &[u8]) -> RawWord {
    if bytes.len() <= ON_HEAP_BIN_LIMIT {
        let data_words = bytes.len().div_ceil(8);
        let total_words = 1 + data_words;
        let top = heap.young_top;
        if let Some(end) = top.checked_add(total_words)
            && let Some(dst) = heap.young.get_mut(top..end)
        {
            dst[0] = RawWord::heap_bin_header(bytes.len());
            pack_bytes_le_into_slice(&mut dst[1..], bytes);
            heap.young_top = end;
            return RawWord::direct(TAG_BOXED, SPACE_YOUNG, top);
        }
        return heap.overflow_mut().alloc_heap_bin(bytes);
    }

    let shared = Arc::new(alloc_tracked_bin_box(bytes));
    alloc_shared_refc_bin_raw(heap, shared)
}

/// Allocates a 2-word `RefcBin` header referencing an existing `Arc<TrackedBinBox>` with zero byte copies.
pub fn alloc_shared_refc_bin_raw(heap: &mut HeapMut<'_>, shared: Arc<TrackedBinBox>) -> RawWord {
    let byte_len = shared.len();
    let bin_id = heap.bins.alloc_shared_arc(shared);
    heap.note_refc_bin_young(byte_len);
    alloc_refc_header(heap, byte_len, bin_id)
}

/// Allocates a uniquely-owned `WritableBin` (`Vec<u8, OriginAlloc<Binary>>`) holding
/// `initial`, with an allocation of `min_capacity` bytes or more.
pub fn alloc_writable_bin_raw(
    heap: &mut HeapMut<'_>,
    initial: &[u8],
    min_capacity: usize,
) -> RawWord {
    let cap = min_capacity.max(initial.len());
    let mut vec: TrackedBinVec = Vec::with_capacity_in(cap, OriginAlloc::new());
    vec.extend_from_slice(initial);
    let byte_len = vec.len();
    let bin_id = heap.bins.alloc_writable(vec);
    heap.note_refc_bin_young(byte_len);
    alloc_refc_header(heap, byte_len, bin_id)
}

/// `bs_init_writable`: an empty writable binary of `size` bytes.
pub fn alloc_init_writable_raw(heap: &mut HeapMut<'_>, size: usize) -> RawWord {
    let vec: TrackedBinVec = Vec::with_capacity_in(size, OriginAlloc::new());
    let bin_id = heap.bins.alloc_writable(vec);
    alloc_refc_header(heap, 0, bin_id)
}

#[inline(always)]
fn alloc_refc_header(heap: &mut HeapMut<'_>, byte_len: usize, bin_id: u32) -> RawWord {
    let top = heap.young_top;
    if let Some(end) = top.checked_add(2)
        && let Some(dst) = heap.young.get_mut(top..end)
    {
        dst[0] = RawWord::refc_bin_header(byte_len);
        dst[1] = RawWord(bin_id as u64);
        heap.young_top = end;
        return RawWord::direct(TAG_BOXED, SPACE_YOUNG, top);
    }
    heap.overflow_mut().alloc_refc_bin(byte_len, bin_id)
}

#[inline(always)]
fn append_target_capacity(new_len: usize) -> usize {
    new_len.saturating_mul(2).max(128)
}

/// Amortized `O(1)` `bs_append`:
/// - When `bin` owns the active `BinBacking::Writable` append frontier (`hdr_byte_len == vec.len()`),
///   appends `extra` **in-place** without copying existing prefix bytes, forecasting any capacity
///   growth against the active isolate binary quota.
/// - Otherwise forks into a fresh `OriginAlloc<Binary>`-tracked `WritableBin` after forecasting
///   the new buffer capacity against the active isolate binary quota, preserving earlier snapshots.
pub fn bs_append_bytes_raw(
    heap: &mut HeapMut<'_>,
    bin: RawWord,
    extra: &[u8],
) -> Result<RawWord, HeapErr> {
    if let Some((hdr_byte_len, bin_id)) = as_direct_refc_bin(heap, bin)
        && let Some(slot) = heap.bins.slots.get_mut(bin_id as usize)
        && let Some(BinBacking::Writable(vec)) = slot.backing.as_mut()
        && hdr_byte_len == vec.len()
    {
        let new_len = hdr_byte_len.saturating_add(extra.len());
        if vec.capacity() < new_len {
            let target_cap = append_target_capacity(new_len).max(vec.capacity());
            check_offheap_binary_quota(target_cap.saturating_sub(vec.capacity()))?;
            vec.reserve_exact(target_cap - vec.len());
        }
        vec.extend_from_slice(extra);
        heap.note_refc_bin_young(extra.len());
        return Ok(alloc_refc_header(heap, new_len, bin_id));
    }

    cold_path();
    let Some(prefix_view) = read_byte_aligned_in_heap(heap, bin) else {
        return Err(HeapErr::BadArg);
    };
    let prefix = prefix_view.as_slice();
    let new_len = prefix.len().saturating_add(extra.len());
    let target_cap = append_target_capacity(new_len);
    check_offheap_binary_quota(target_cap)?;
    let mut vec: TrackedBinVec = Vec::with_capacity_in(target_cap, OriginAlloc::new());
    vec.extend_from_slice(prefix);
    vec.extend_from_slice(extra);
    let bin_id = heap.bins.alloc_writable(vec);
    heap.note_refc_bin_young(new_len);
    Ok(alloc_refc_header(heap, new_len, bin_id))
}

/// Decodes `(byte_len, bin_id)` only when `raw` itself is a direct `HDR_REFC_BIN` object
/// (including spilled `TAG_OVERFLOW` headers via `HeapMut::object_tail`), excluding `SubBin` windows.
fn as_direct_refc_bin(heap: &HeapMut<'_>, raw: RawWord) -> Option<(usize, u32)> {
    let tail = heap.object_tail(raw, TAG_BOXED)?;
    let pair = tail.get(..2)?;
    if (pair[0].0 & HDR_SUBTAG_MASK) != HDR_REFC_BIN {
        return None;
    }
    let byte_len = RawWord::header_payload(pair[0].0);
    let bin_id = pair[1].0 as u32;
    Some((byte_len, bin_id))
}

/// Converts a borrowed Rust subslice `subslice` of `backing` into a 4-word byte-aligned BEAM
/// `SubBin` (`[HDR_SUB_BIN, orig_bin, byte_offset, byte_len]`) using `[u8]::subslice_range`.
///
/// Caller contract:
/// - `orig_bin` must be a root `HeapBin` or `RefcBin` (not a `SubBin` window) whose complete
///   byte range starts at `backing[0]` and covers at least `range.end` bytes; the resulting
///   `SubBin` stores `range.start` directly as an offset into `orig_bin`.
/// - To slice a `SubBin` window, pass its underlying root binary with that root's full backing
///   slice, or use [`sub_binary_slice_raw`].
#[inline(always)]
pub fn sub_binary_from_borrowed_subslice(
    heap: &mut HeapMut<'_>,
    orig_bin: RawWord,
    backing: &[u8],
    subslice: &[u8],
) -> Result<RawWord, HeapErr> {
    let Some(range) = backing.subslice_range(subslice) else {
        return Err(HeapErr::BadArg);
    };
    debug_assert!(
        heap.object_tail(orig_bin, TAG_BOXED)
            .and_then(|tail| tail.first())
            .is_some_and(|hdr| {
                let subtag = hdr.0 & HDR_SUBTAG_MASK;
                (subtag == HDR_HEAP_BIN || subtag == HDR_REFC_BIN)
                    && RawWord::header_payload(hdr.0) >= range.end
            }),
        "orig_bin must be a root HeapBin/RefcBin covering backing's subslice range"
    );
    alloc_sub_bin_raw(
        heap,
        0,
        0,
        orig_bin,
        range.start,
        range.end.saturating_sub(range.start),
    )
}

/// Returns the base allocation address (`as_ptr() as usize`) of the underlying off-heap buffer
/// for a `RefcBin`/`WritableBin`, recursively following any `HDR_SUB_BIN` to its root `RefcBin`.
///
/// The returned address identifies the root backing allocation (not shifted by a `SubBin`'s
/// byte offset) and is intended for provenance and zero-copy sharing checks. Returns `None` for
/// inline `HeapBin`s, non-binaries, or missing backing slots.
pub fn offheap_buffer_ptr(read: &TurnRead<'_, '_>, word: BrandWord<'_>) -> Option<usize> {
    let tail = read.object_slice(word.raw(), TAG_BOXED)?;
    let hdr = tail.first()?.0;
    match hdr & HDR_SUBTAG_MASK {
        HDR_REFC_BIN => {
            let bin_id = tail.get(1)?.0 as u32;
            let backing = read.bins().slots.get(bin_id as usize)?.backing.as_ref()?;
            Some(backing.as_slice().as_ptr() as usize)
        }
        HDR_SUB_BIN => {
            let orig = BrandWord::from_raw_unchecked_brand(*tail.get(1)?);
            offheap_buffer_ptr(read, orig)
        }
        _ => None,
    }
}

/// The native resource whose bytes `raw` (a binary or a window onto one) refers
/// to, as `enif_get_resource` finds it through the binary's reference.
pub fn binary_resource_in_heap(heap: &HeapMut<'_>, raw: RawWord) -> Option<ColdHandleId> {
    let tail = heap.object_tail(raw, TAG_BOXED)?;
    match tail.first()?.0 & HDR_SUBTAG_MASK {
        HDR_REFC_BIN => {
            let bin_id = tail.get(1)?.0 as u32;
            match heap.bins.slots.get(bin_id as usize)?.backing.as_ref()? {
                BinBacking::Shared(shared) => shared.resource().map(|resource| resource.id()),
                BinBacking::Writable(_) => None,
            }
        }
        HDR_SUB_BIN => binary_resource_in_heap(heap, *tail.get(1)?),
        _ => None,
    }
}

/// Allocates a 4-word zero-copy `SubBin` byte window on `Young` (spilling to `OverflowScratch`
/// when `Young` lacks 4 words or `orig_bin` is `TAG_OVERFLOW`).
///
/// Validates that `bin` is a byte-aligned whole-byte binary (`bit_len_rem == 0 && bit_off_rem == 0`)
/// and that `byte_offset + byte_len <= avail_bytes`. Rejects bitstrings and bit-shifted whole-byte
/// `SubBin`s with `Err(HeapErr::BadArg)` (use [`binary_part_signed_raw`] or
/// [`sub_bitstring_slice_raw`] when bit-shifted whole-byte views must be sliced).
#[inline(always)]
pub fn sub_binary_slice_raw(
    heap: &mut HeapMut<'_>,
    bin: RawWord,
    byte_offset: usize,
    byte_len: usize,
) -> Result<RawWord, HeapErr> {
    let w = bin.0;
    let top = heap.young_top;
    if (w & TAG_MASK) == TAG_BOXED && top <= heap.young.len() {
        let (young_init, young_free) = heap.young.split_at_mut(top);
        let src_slice: &[RawWord] = match ((w >> 3) as usize) & 0b11 {
            SPACE_YOUNG => young_init,
            SPACE_OLD => heap.old,
            SPACE_LITERAL => heap.lit.newest(heap.lit_upgrade.as_ref()),
            _ => return sub_binary_slice_slow(heap, bin, byte_offset, byte_len),
        };
        let idx = (w >> 5) as usize;
        if let Some(&hdr_word) = src_slice.get(idx) {
            let hdr = hdr_word.0;
            let subtag = hdr & HDR_SUBTAG_MASK;
            if subtag == HDR_HEAP_BIN || subtag == HDR_REFC_BIN {
                let total_len = RawWord::header_payload(hdr);
                let Some(end_byte) = byte_offset.checked_add(byte_len) else {
                    return Err(HeapErr::BadArg);
                };
                if end_byte > total_len {
                    return Err(HeapErr::BadArg);
                }
                if let Some(dst) = young_free.get_mut(..4) {
                    dst[0] = RawWord::sub_bin_header(0, 0);
                    dst[1] = bin;
                    dst[2] = RawWord(byte_offset as u64);
                    dst[3] = RawWord(byte_len as u64);
                    heap.young_top = top + 4;
                    return Ok(RawWord::direct(TAG_BOXED, SPACE_YOUNG, top));
                }
            }
        }
    }
    sub_binary_slice_slow(heap, bin, byte_offset, byte_len)
}

#[inline(never)]
#[cold]
fn sub_binary_slice_slow(
    heap: &mut HeapMut<'_>,
    bin: RawWord,
    byte_offset: usize,
    byte_len: usize,
) -> Result<RawWord, HeapErr> {
    cold_path();
    let Some((orig_bin, base_byte_off, avail_bytes, bit_len_rem, bit_off_rem)) =
        unwrap_bin_window_in_heap(heap, bin)
    else {
        return Err(HeapErr::BadArg);
    };
    if bit_len_rem != 0 || bit_off_rem != 0 {
        return Err(HeapErr::BadArg);
    }
    let Some(end_byte) = byte_offset.checked_add(byte_len) else {
        return Err(HeapErr::BadArg);
    };
    if end_byte > avail_bytes {
        return Err(HeapErr::BadArg);
    }
    alloc_sub_bin_raw(heap, 0, 0, orig_bin, base_byte_off + byte_offset, byte_len)
}

/// Allocates a 4-word zero-copy `SubBin` bit-level window (`bit_offset`, `bit_len`).
///
/// Validates that `bin` is a `HeapBin`, `RefcBin`, or `SubBin` and that
/// `bit_offset + bit_len <= avail_bits`.
pub fn sub_bitstring_slice_raw(
    heap: &mut HeapMut<'_>,
    bin: RawWord,
    bit_offset: usize,
    bit_len: usize,
) -> Result<RawWord, HeapErr> {
    let Some((orig_bin, base_byte_off, avail_bytes, bit_len_rem, bit_off_rem)) =
        unwrap_bin_window_in_heap(heap, bin)
    else {
        return Err(HeapErr::BadArg);
    };
    let avail_bits = avail_bytes
        .saturating_mul(8)
        .saturating_add(bit_len_rem as usize);
    let Some(end_bit) = bit_offset.checked_add(bit_len) else {
        return Err(HeapErr::BadArg);
    };
    if end_bit > avail_bits {
        return Err(HeapErr::BadArg);
    }
    let total_bit_off = base_byte_off
        .saturating_mul(8)
        .saturating_add(bit_off_rem as usize)
        .saturating_add(bit_offset);
    alloc_sub_bin_raw(
        heap,
        (bit_len & 7) as u8,
        (total_bit_off & 7) as u8,
        orig_bin,
        total_bit_off >> 3,
        bit_len >> 3,
    )
}

/// Low-level unchecked `SubBin` descriptor allocator.
///
/// Caller contract:
/// - `orig_bin` must already be a validated root `HeapBin` or `RefcBin` (never a nested `SubBin`).
/// - `bit_len_rem < 8`, `bit_off_rem < 8`, and the described bit window must lie within `orig_bin`.
///
/// Placement: writes 4 words into `Young` when `orig_bin` is not `TAG_OVERFLOW` and `Young` has
/// room; otherwise spills into `OverflowScratch`. Currently infallible (always returns `Ok`).
#[inline(always)]
pub fn alloc_sub_bin_raw(
    heap: &mut HeapMut<'_>,
    bit_len_rem: u8,
    bit_off_rem: u8,
    orig_bin: RawWord,
    byte_offset: usize,
    byte_len: usize,
) -> Result<RawWord, HeapErr> {
    debug_assert!(bit_len_rem < 8 && bit_off_rem < 8);
    let top = heap.young_top;
    if (orig_bin.0 & TAG_MASK) != TAG_OVERFLOW
        && let Some(end) = top.checked_add(4)
        && let Some(dst) = heap.young.get_mut(top..end)
    {
        dst[0] = RawWord::sub_bin_header(bit_len_rem, bit_off_rem);
        dst[1] = orig_bin;
        dst[2] = RawWord(byte_offset as u64);
        dst[3] = RawWord(byte_len as u64);
        heap.young_top = end;
        return Ok(RawWord::direct(TAG_BOXED, SPACE_YOUNG, top));
    }
    Ok(heap
        .overflow_mut()
        .alloc_sub_bin(bit_len_rem, bit_off_rem, orig_bin, byte_offset, byte_len))
}

/// Unwraps descriptor coordinates `(orig_bin, base_bit_offset, avail_bits)` for any `HeapBin`,
/// `RefcBin`, `SubBin`, or `HDR_MATCH_CTX` (`t_bs_matchable`).
///
/// Note: reads descriptor headers only without verifying that `orig_bin`'s backing slice is
/// readable or covers the window. Callers constructing or copying bytes must validate root
/// readability before reading payload bytes.
pub fn unwrap_bit_window_in_heap(
    heap: &HeapMut<'_>,
    raw: RawWord,
) -> Option<(RawWord, usize, usize)> {
    let tail = heap.object_tail(raw, TAG_BOXED)?;
    let hdr = tail.first()?.0;
    match hdr & HDR_SUBTAG_MASK {
        HDR_HEAP_BIN | HDR_REFC_BIN => {
            Some((raw, 0, RawWord::header_payload(hdr).saturating_mul(8)))
        }
        HDR_SUB_BIN => {
            let sub = tail.get(..4)?;
            let (bit_len_rem, bit_off_rem) = RawWord::sub_bin_rem_bits(hdr);
            let base = (sub[2].0 as usize)
                .saturating_mul(8)
                .saturating_add(bit_off_rem as usize);
            let len = (sub[3].0 as usize)
                .saturating_mul(8)
                .saturating_add(bit_len_rem as usize);
            Some((sub[1], base, len))
        }
        HDR_MATCH_CTX => {
            let mc = tail.get(..4)?;
            // An old-resident context's cursor advances queue as intra-scope
            // old-word writes; read them through the same overlay the match
            // readers use, not the stale base tail.
            let bit_off = if raw.ptr_space() == SPACE_OLD {
                heap.read_old_word(raw.ptr_index() + 2).unwrap_or(mc[2]).0
            } else {
                mc[2].0
            } as usize;
            let bit_lim = mc[3].0 as usize;
            Some((mc[1], bit_off, bit_lim.saturating_sub(bit_off)))
        }
        _ => None,
    }
}

/// Extracts `bit_len` bits starting at `bit_offset` within `bin` obeying OTP's exact
/// `512`-bit (`ON_HEAP_BIN_LIMIT * 8`) ownership boundary:
/// - `bit_len <= 512`: copies the bits into an independent `HeapBin` (wrapped in a `SubBin`
///   over that `HeapBin` when `bit_len % 8 != 0`), retaining zero reference to any parent `RefcBin`.
/// - `bit_len > 512`: allocates a zero-copy `SubBin` retaining `orig_bin`.
pub fn extract_otp_bitstring_raw(
    heap: &mut HeapMut<'_>,
    bin: RawWord,
    bit_offset: usize,
    bit_len: usize,
) -> Result<RawWord, HeapErr> {
    let Some((orig_bin, base_bit_off, avail_bits)) = unwrap_bit_window_in_heap(heap, bin) else {
        return Err(HeapErr::BadArg);
    };
    let Some(end_bit) = bit_offset.checked_add(bit_len) else {
        return Err(HeapErr::BadArg);
    };
    if end_bit > avail_bits {
        return Err(HeapErr::BadArg);
    }
    if bit_len == 0 {
        return Ok(alloc_binary_raw(heap, &[]));
    }
    let abs_bit_off = base_bit_off.saturating_add(bit_offset);
    if bit_len <= ON_HEAP_BIN_LIMIT * 8 {
        let out_bytes = (bit_len + 7) >> 3;
        let mut buf = [0u8; ON_HEAP_BIN_LIMIT];
        let copied_ok = {
            let Some(orig_tail) = heap.object_tail(orig_bin, TAG_BOXED) else {
                return Err(HeapErr::BadArg);
            };
            let Some(&orig_hdr_w) = orig_tail.first() else {
                return Err(HeapErr::BadArg);
            };
            let orig_hdr = orig_hdr_w.0;
            let root_len = RawWord::header_payload(orig_hdr);
            let Some(root_view) = extract_bytes_from_root_tail(orig_tail, heap.bins, 0, root_len)
            else {
                return Err(HeapErr::BadArg);
            };
            let src = root_view.as_slice();
            if (abs_bit_off & 7) == 0 && (bit_len & 7) == 0 {
                let b_off = abs_bit_off >> 3;
                if let Some(sub) = src.get(b_off..b_off + out_bytes) {
                    buf[..out_bytes].copy_from_slice(sub);
                    true
                } else {
                    false
                }
            } else {
                let mut ok = true;
                for k in 0..bit_len {
                    let sbit = abs_bit_off + k;
                    let Some(&sb) = src.get(sbit >> 3) else {
                        ok = false;
                        break;
                    };
                    let bit = (sb >> (7 - (sbit & 7))) & 1;
                    buf[k >> 3] |= bit << (7 - (k & 7));
                }
                ok
            }
        };
        if !copied_ok {
            return Err(HeapErr::BadArg);
        }
        let hb = alloc_binary_raw(heap, &buf[..out_bytes]);
        if (bit_len & 7) == 0 {
            Ok(hb)
        } else {
            alloc_sub_bin_raw(heap, (bit_len & 7) as u8, 0, hb, 0, bit_len >> 3)
        }
    } else {
        alloc_sub_bin_raw(
            heap,
            (bit_len & 7) as u8,
            (abs_bit_off & 7) as u8,
            orig_bin,
            abs_bit_off >> 3,
            bit_len >> 3,
        )
    }
}

/// OTP `binary:referenced_byte_size/1` over any bitstring (`HeapBin`, `RefcBin`, `SubBin`, `MatchCtx`):
/// - For a `RefcBin`-backed window, reports the retained `RefcBin` allocation byte size,
///   requiring both the slot-id word and a live backing entry in `heap.bins` (returning
///   `Err(HeapErr::BadArg)` on incomplete metadata or missing backing, matching byte readers).
/// - For an inline `HeapBin`-backed value, reports complete bytes (`bit_len >> 3`, excluding partial tail bits).
pub fn bitstring_referenced_byte_size_raw(
    heap: &HeapMut<'_>,
    bin: RawWord,
) -> Result<usize, HeapErr> {
    let Some((orig_bin, _, bit_len)) = unwrap_bit_window_in_heap(heap, bin) else {
        return Err(HeapErr::BadArg);
    };
    let Some(orig_tail) = heap.object_tail(orig_bin, TAG_BOXED) else {
        return Err(HeapErr::BadArg);
    };
    let Some(&orig_hdr_w) = orig_tail.first() else {
        return Err(HeapErr::BadArg);
    };
    let orig_hdr = orig_hdr_w.0;
    match orig_hdr & HDR_SUBTAG_MASK {
        HDR_REFC_BIN => {
            let byte_len = RawWord::header_payload(orig_hdr);
            let bin_id = orig_tail.get(1).ok_or(HeapErr::BadArg)?.0 as u32;
            let backing = heap
                .bins
                .slots
                .get(bin_id as usize)
                .and_then(|s| s.backing.as_ref())
                .ok_or(HeapErr::BadArg)?;
            Ok(match backing {
                BinBacking::Shared(shared) => shared.len().max(byte_len),
                BinBacking::Writable(vec) => vec.capacity().max(byte_len),
            })
        }
        HDR_HEAP_BIN => Ok(bit_len >> 3),
        _ => Err(HeapErr::BadArg),
    }
}

/// OTP `binary:part/3` signed-length entry point (negative `len` slices `[pos + len .. pos]`),
/// accepting any semantic whole-byte binary (`bit_len % 8 == 0`, including bit-shifted `SubBin`s
/// and `HDR_MATCH_CTX`) and enforcing OTP's `<= 64`-byte copy threshold.
#[inline(always)]
pub fn binary_part_signed_raw(
    heap: &mut HeapMut<'_>,
    bin: RawWord,
    pos: i64,
    len: i64,
) -> Result<RawWord, HeapErr> {
    if pos < 0 {
        return Err(HeapErr::BadArg);
    }
    let Some((_, _, avail_bits)) = unwrap_bit_window_in_heap(heap, bin) else {
        return Err(HeapErr::BadArg);
    };
    if (avail_bits & 7) != 0 {
        return Err(HeapErr::BadArg);
    }
    let avail_bytes = avail_bits >> 3;
    let (start_byte, byte_len) = if len >= 0 {
        (pos as usize, len as usize)
    } else {
        let abs_len = len.unsigned_abs() as usize;
        let pos_u = pos as usize;
        let Some(start) = pos_u.checked_sub(abs_len) else {
            return Err(HeapErr::BadArg);
        };
        (start, abs_len)
    };
    let Some(end_byte) = start_byte.checked_add(byte_len) else {
        return Err(HeapErr::BadArg);
    };
    if end_byte > avail_bytes {
        return Err(HeapErr::BadArg);
    }
    extract_otp_bitstring_raw(
        heap,
        bin,
        start_byte.saturating_mul(8),
        byte_len.saturating_mul(8),
    )
}

/// OTP `erlang:byte_size/1` implementation (rounds up trailing bits on bitstrings & `HDR_MATCH_CTX`).
#[inline(always)]
pub fn binary_byte_size_raw(heap: &HeapMut<'_>, bin: RawWord) -> Result<RawWord, HeapErr> {
    let Some(tail) = heap.object_tail(bin, TAG_BOXED) else {
        return Err(HeapErr::BadArg);
    };
    let Some(&hdr_word) = tail.first() else {
        return Err(HeapErr::BadArg);
    };
    let hdr = hdr_word.0;
    let bytes = match hdr & HDR_SUBTAG_MASK {
        HDR_HEAP_BIN | HDR_REFC_BIN => RawWord::header_payload(hdr),
        HDR_SUB_BIN => {
            let Some(&len_word) = tail.get(3) else {
                return Err(HeapErr::BadArg);
            };
            let (bit_len_rem, _) = RawWord::sub_bin_rem_bits(hdr);
            (len_word.0 as usize) + usize::from(bit_len_rem != 0)
        }
        HDR_MATCH_CTX => {
            let Some(mc) = tail.get(..4) else {
                return Err(HeapErr::BadArg);
            };
            // Same active-cursor read as [`unwrap_bit_window_in_heap`]: an
            // old-resident context's advances queue as intra-scope old-word
            // writes, and a stale base tail would report a larger remainder.
            let bit_off = if bin.ptr_space() == SPACE_OLD {
                heap.read_old_word(bin.ptr_index() + 2).unwrap_or(mc[2]).0
            } else {
                mc[2].0
            };
            let rem_bits = mc[3].0.saturating_sub(bit_off);
            ((rem_bits + 7) >> 3) as usize
        }
        _ => return Err(HeapErr::BadArg),
    };
    Ok(RawWord::small(bytes as i64))
}

fn unwrap_bin_window_in_heap(
    heap: &HeapMut<'_>,
    raw: RawWord,
) -> Option<(RawWord, usize, usize, u8, u8)> {
    let tail = heap.object_tail(raw, TAG_BOXED)?;
    let hdr = tail.first()?.0;
    match hdr & HDR_SUBTAG_MASK {
        HDR_HEAP_BIN | HDR_REFC_BIN => Some((raw, 0, RawWord::header_payload(hdr), 0, 0)),
        HDR_SUB_BIN => {
            let sub = tail.get(..4)?;
            let (bit_len_rem, bit_off_rem) = RawWord::sub_bin_rem_bits(hdr);
            Some((
                sub[1],
                sub[2].0 as usize,
                sub[3].0 as usize,
                bit_len_rem,
                bit_off_rem,
            ))
        }
        _ => None,
    }
}

fn read_byte_aligned_in_heap<'a>(heap: &'a HeapMut<'_>, raw: RawWord) -> Option<BinView<'a>> {
    WholeByteWindow::in_heap(heap, raw)
        .filter(|window| window.bit_off_rem == 0)?
        .read(heap.bins)
}

/// Reads a byte-aligned whole-byte binary inside a `TurnRead` scope as [`BinView::Borrowed`]
/// (off-heap `RefcBin`/`WritableBin` or aligned `SubBin` over one), [`BinView::Inline`]
/// (`<= 64 B` `HeapBin` slice), or [`BinView::Owned`] (`> 64 B` literal `HeapBin` slice).
///
/// Alignment contract: requires both whole-byte length (`bit_len_rem == 0`) and byte-aligned
/// backing offset (`bit_off_rem == 0`). Returns `None` for bitstrings and for bit-shifted
/// whole-byte `SubBin` views; use [`read_binary_any_offset`] when bit-shifted whole-byte
/// binaries must be accepted.
pub fn read_binary<'a, 'turn>(
    read: &'a TurnRead<'a, 'turn>,
    word: BrandWord<'turn>,
) -> Option<BinView<'a>> {
    let (root_tail, byte_off, byte_len) = aligned_bin_window(read, word)?;
    extract_bytes_from_root_tail(root_tail, read.bins(), byte_off, byte_len)
}

/// Reads bytes `from..from + len` of the binary [`read_binary`] accepts,
/// extracting only that range: off-heap bytes stay [`BinView::Borrowed`] and a
/// literal `HeapBin` unpacks just the requested span. Returns `None` when the
/// range extends past the binary.
pub fn read_binary_range<'a, 'turn>(
    read: &'a TurnRead<'a, 'turn>,
    word: BrandWord<'turn>,
    from: usize,
    len: usize,
) -> Option<BinView<'a>> {
    let (root_tail, byte_off, byte_len) = aligned_bin_window(read, word)?;
    if from.checked_add(len)? > byte_len {
        return None;
    }
    extract_bytes_from_root_tail(root_tail, read.bins(), byte_off + from, len)
}

/// The root binary tail, byte offset and byte length of a byte-aligned
/// whole-byte binary or sub-binary.
fn aligned_bin_window<'a>(
    read: &'a TurnRead<'a, '_>,
    word: BrandWord<'_>,
) -> Option<(&'a [RawWord], usize, usize)> {
    let tail = read.object_slice(word.raw(), TAG_BOXED)?;
    let hdr = tail.first()?.0;
    match hdr & HDR_SUBTAG_MASK {
        HDR_HEAP_BIN | HDR_REFC_BIN => Some((tail, 0, RawWord::header_payload(hdr))),
        HDR_SUB_BIN => {
            let sub = tail.get(..4)?;
            let (bit_len_rem, bit_off_rem) = RawWord::sub_bin_rem_bits(hdr);
            if bit_len_rem != 0 || bit_off_rem != 0 {
                return None;
            }
            let orig_tail = read.object_slice(sub[1], TAG_BOXED)?;
            Some((orig_tail, sub[2].0 as usize, sub[3].0 as usize))
        }
        _ => None,
    }
}

/// A whole-byte window (`bit_len_rem == 0`) at any bit offset of its root binary. The bounds
/// against the root are checked by [`Self::checked_len`] and [`Self::read`], not on decoding.
#[derive(Clone, Copy)]
struct WholeByteWindow<'a> {
    root_tail: &'a [RawWord],
    byte_off: usize,
    bit_off_rem: u8,
    byte_len: usize,
}

impl<'a> WholeByteWindow<'a> {
    /// Decodes the `HeapBin`, `RefcBin` or `SubBin` at `tail`, finding a sub-binary's root with
    /// `root_tail`. A bitstring with trailing bits and a match context are not whole-byte binaries.
    #[inline]
    fn decode(
        tail: &'a [RawWord],
        root_tail: impl FnOnce(RawWord) -> Option<&'a [RawWord]>,
    ) -> Option<Self> {
        let hdr = tail.first()?.0;
        match hdr & HDR_SUBTAG_MASK {
            HDR_HEAP_BIN | HDR_REFC_BIN => Some(Self {
                root_tail: tail,
                byte_off: 0,
                bit_off_rem: 0,
                byte_len: RawWord::header_payload(hdr),
            }),
            HDR_SUB_BIN => {
                let sub = tail.get(..4)?;
                let (bit_len_rem, bit_off_rem) = RawWord::sub_bin_rem_bits(hdr);
                if bit_len_rem != 0 {
                    return None;
                }
                Some(Self {
                    root_tail: root_tail(sub[1])?,
                    byte_off: sub[2].0 as usize,
                    bit_off_rem,
                    byte_len: sub[3].0 as usize,
                })
            }
            _ => None,
        }
    }

    #[inline]
    fn in_turn(read: &'a TurnRead<'a, '_>, word: BrandWord<'_>) -> Option<Self> {
        let boxed_tail = |raw: RawWord| read.object_slice(raw, TAG_BOXED);
        Self::decode(boxed_tail(word.raw())?, boxed_tail)
    }

    #[inline]
    fn in_heap(heap: &'a HeapMut<'_>, raw: RawWord) -> Option<Self> {
        Self::decode(heap.object_tail(raw, TAG_BOXED)?, |root| {
            heap.object_tail(root, TAG_BOXED)
        })
    }

    /// The byte length, when the root is readable and covers the whole window.
    fn checked_len(&self, bins: &OffHeapBinTable) -> Option<usize> {
        let root_len = validate_root_bin_tail(self.root_tail, bins)?;
        self.fits(root_len).then_some(self.byte_len)
    }

    /// Whether a root of `root_len` bytes covers the whole window.
    fn fits(&self, root_len: usize) -> bool {
        self.byte_off
            .checked_add(self.byte_len)
            .and_then(|end| end.checked_add(usize::from(self.bit_off_rem != 0)))
            .is_some_and(|end| end <= root_len)
    }

    /// The sub-window of bytes `from..from + len`; `None` when it extends past this window or the
    /// root does not cover the whole window.
    fn range(self, bins: &OffHeapBinTable, from: usize, len: usize) -> Option<Self> {
        if from.checked_add(len)? > self.checked_len(bins)? {
            return None;
        }
        Some(Self {
            byte_off: self.byte_off.checked_add(from)?,
            byte_len: len,
            ..self
        })
    }

    #[inline]
    fn read(&self, bins: &'a OffHeapBinTable) -> Option<BinView<'a>> {
        if self.bit_off_rem == 0 {
            return extract_bytes_from_root_tail(
                self.root_tail,
                bins,
                self.byte_off,
                self.byte_len,
            );
        }
        self.read_shifted(bins)
    }

    fn read_shifted(&self, bins: &'a OffHeapBinTable) -> Option<BinView<'a>> {
        if self.byte_len == 0 {
            return self.checked_len(bins).map(|_| BinView::Borrowed(&[]));
        }
        if self.byte_len <= ON_HEAP_BIN_LIMIT {
            return self.read_shifted_small_root_bytes(bins);
        }
        let shift = self.bit_off_rem;
        let span = self.byte_len.checked_add(1)?;
        let mut bytes =
            match extract_bytes_from_root_tail(self.root_tail, bins, self.byte_off, span)? {
                BinView::Owned(mut buf) => {
                    for i in 0..self.byte_len {
                        buf[i] = join_shifted(buf[i], buf[i + 1], shift);
                    }
                    buf
                }
                view => view
                    .as_slice()
                    .array_windows::<2>()
                    .map(|&[hi, lo]| join_shifted(hi, lo, shift))
                    .collect(),
            };
        bytes.truncate(self.byte_len);
        Some(BinView::Owned(bytes))
    }

    /// Realigns a shifted window of `1..=64` bytes without a Rust heap allocation. Its source span
    /// is one byte longer than the window, so a 64-byte window has its own 65-byte scratch buffer.
    fn read_shifted_small_root_bytes(&self, bins: &OffHeapBinTable) -> Option<BinView<'a>> {
        let hdr = self.root_tail.first()?.0;
        let total = RawWord::header_payload(hdr);
        let end = self.byte_off.checked_add(self.byte_len)?.checked_add(1)?;
        if end > total {
            return None;
        }
        let mut scratch = [0u8; ON_HEAP_BIN_LIMIT + 1];
        let src = match hdr & HDR_SUBTAG_MASK {
            HDR_HEAP_BIN => {
                let words = self.root_tail.get(1..1 + total.div_ceil(8))?;
                let dst = scratch.get_mut(..=self.byte_len)?;
                unpack_packed_bytes(words, self.byte_off, dst)?;
                &*dst
            }
            HDR_REFC_BIN => {
                let bin_id = self.root_tail.get(1)?.0 as u32;
                bins.get_slice(bin_id, total)?.get(self.byte_off..end)?
            }
            _ => return None,
        };
        let mut buf = [0u8; ON_HEAP_BIN_LIMIT];
        for (dst, &[hi, lo]) in buf.iter_mut().zip(src.array_windows::<2>()) {
            *dst = join_shifted(hi, lo, self.bit_off_rem);
        }
        Some(BinView::Inline {
            buf,
            len: self.byte_len as u8,
        })
    }
}

/// The byte that starts `shift` bits (`1..8`) into `hi` and ends in `lo`.
#[inline(always)]
const fn join_shifted(hi: u8, lo: u8, shift: u8) -> u8 {
    (hi << shift) | (lo >> (8 - shift))
}

/// The byte length of a whole-byte binary at any bit offset, checked against its root without
/// allocating or reading payload bytes. Returns `None` for a bitstring with trailing bits, a
/// match context, any other term, and a window its root does not cover.
///
/// Callers with a size cap check it here before realigning a shifted binary.
pub fn read_whole_byte_len<'a, 'turn>(
    read: &'a TurnRead<'a, 'turn>,
    word: BrandWord<'turn>,
) -> Option<usize> {
    WholeByteWindow::in_turn(read, word)?.checked_len(read.bins())
}

/// [`read_whole_byte_len`] over a live heap, including terms in its overflow space.
pub fn read_whole_byte_len_in_heap(heap: &HeapMut<'_>, raw: RawWord) -> Option<usize> {
    WholeByteWindow::in_heap(heap, raw)?.checked_len(heap.bins)
}

/// Reads a whole-byte binary (`bit_len_rem == 0`) at any bit offset, as ERTS's
/// `erts_get_aligned_binary_bytes` does.
///
/// A byte-aligned binary reads as [`read_binary`] reads it. A bit-shifted `SubBin` is realigned
/// into [`BinView::Inline`] up to [`ON_HEAP_BIN_LIMIT`] bytes and [`BinView::Owned`] beyond.
/// Returns `None` for a bitstring with trailing bits and for a match context.
pub fn read_binary_any_offset<'a, 'turn>(
    read: &'a TurnRead<'a, 'turn>,
    word: BrandWord<'turn>,
) -> Option<BinView<'a>> {
    WholeByteWindow::in_turn(read, word)?.read(read.bins())
}

/// [`read_binary_any_offset`] over a live heap, including terms in its overflow space.
pub fn read_binary_any_offset_in_heap<'a>(
    heap: &'a HeapMut<'_>,
    raw: RawWord,
) -> Option<BinView<'a>> {
    WholeByteWindow::in_heap(heap, raw)?.read(heap.bins)
}

/// The bytes of a whole-byte binary at any bit offset, read in place: [`Self::get`] realigns
/// one byte at a time, so indexing a bit-shifted or on-heap binary allocates nothing.
#[derive(Clone, Copy)]
pub struct BinBytes<'a> {
    window: WholeByteWindow<'a>,
    bins: &'a OffHeapBinTable,
    /// The root's bytes when it is off-heap; an on-heap root packs them into words.
    offheap: Option<&'a [u8]>,
}

impl<'a> BinBytes<'a> {
    /// The binary `raw`, when [`read_binary_any_offset_in_heap`] accepts it.
    #[must_use]
    pub fn in_heap(heap: &'a HeapMut<'_>, raw: RawWord) -> Option<Self> {
        Self::new(WholeByteWindow::in_heap(heap, raw)?, heap.bins)
    }

    /// The binary `word`, when [`read_binary_any_offset`] accepts it.
    #[inline]
    #[must_use]
    pub fn in_turn<'turn>(read: &'a TurnRead<'a, 'turn>, word: BrandWord<'turn>) -> Option<Self> {
        Self::new(WholeByteWindow::in_turn(read, word)?, read.bins())
    }

    #[inline]
    fn new(window: WholeByteWindow<'a>, bins: &'a OffHeapBinTable) -> Option<Self> {
        let hdr = window.root_tail.first()?.0;
        let root_len = RawWord::header_payload(hdr);
        let offheap = match hdr & HDR_SUBTAG_MASK {
            HDR_HEAP_BIN => {
                window.root_tail.get(1..1 + root_len.div_ceil(8))?;
                None
            }
            HDR_REFC_BIN => {
                let bin_id = window.root_tail.get(1)?.0 as u32;
                Some(bins.get_slice(bin_id, root_len)?)
            }
            _ => return None,
        };
        window.fits(root_len).then_some(Self {
            window,
            bins,
            offheap,
        })
    }

    #[inline]
    #[must_use]
    pub const fn len(&self) -> usize {
        self.window.byte_len
    }

    #[inline]
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.window.byte_len == 0
    }

    /// The bytes themselves, when they lie contiguous and byte-aligned off the heap. Every
    /// empty binary borrows.
    #[must_use]
    pub fn borrowed(&self) -> Option<&'a [u8]> {
        let WholeByteWindow {
            byte_off,
            bit_off_rem,
            byte_len,
            ..
        } = self.window;
        if byte_len == 0 {
            return Some(&[]);
        }
        if bit_off_rem != 0 {
            return None;
        }
        self.offheap?.get(byte_off..byte_off + byte_len)
    }

    /// Byte `idx`, or `None` past the end.
    #[inline]
    #[must_use]
    pub fn get(&self, idx: usize) -> Option<u8> {
        if idx >= self.window.byte_len {
            return None;
        }
        let at = self.window.byte_off + idx;
        let first = self.root_byte(at)?;
        match self.window.bit_off_rem {
            0 => Some(first),
            shift => Some(join_shifted(first, self.root_byte(at + 1)?, shift)),
        }
    }

    #[inline]
    fn root_byte(&self, at: usize) -> Option<u8> {
        match self.offheap {
            Some(bytes) => bytes.get(at).copied(),
            None => {
                let word = self.window.root_tail.get(1 + at / 8)?.0;
                Some(word.to_le_bytes()[at % 8])
            }
        }
    }

    /// Writes all the bytes to `dst`, which must be [`Self::len`] long. A bit-shifted binary
    /// is realigned straight into `dst`.
    ///
    /// # Panics
    ///
    /// When `dst` is of any other length.
    pub fn copy_to(&self, dst: &mut [u8]) {
        assert_eq!(dst.len(), self.len(), "destination length");
        let WholeByteWindow {
            root_tail,
            byte_off,
            bit_off_rem: shift,
            byte_len,
        } = self.window;
        match self.offheap {
            _ if byte_len == 0 => {}
            Some(src) if shift == 0 => dst.copy_from_slice(&src[byte_off..byte_off + byte_len]),
            Some(src) => {
                let src = src[byte_off..=byte_off + byte_len].array_windows::<2>();
                for (dst, &[hi, lo]) in dst.iter_mut().zip(src) {
                    *dst = join_shifted(hi, lo, shift);
                }
            }
            None if shift == 0 => {
                unpack_packed_bytes(&root_tail[1..], byte_off, dst).expect("a covered window");
            }
            None => {
                for (idx, dst) in dst.iter_mut().enumerate() {
                    *dst = self.get(idx).expect("a covered window");
                }
            }
        }
    }

    /// All the bytes as one slice, as [`read_binary_any_offset`] reads them.
    #[must_use]
    pub fn read(&self) -> Option<BinView<'a>> {
        self.window.read(self.bins)
    }
}

/// Bytes a caller keeps across turns, in storage the process owns.
pub type KeptBytes = Vec<u8, OriginAlloc<Processes>>;

/// Copies a whole-byte binary of more than 64 bytes once, straight from its backing into
/// process-owned storage, for a caller that keeps the bytes across turns.
///
/// This covers the windows [`read_binary_any_offset_in_heap`] can only answer with a fresh
/// untracked `Vec`: a bit-shifted window, which it realigns, and a byte-aligned one inside a
/// packed heap binary such as a BEAM literal, which it unpacks. A byte-aligned window of an
/// off-heap binary is borrowed, so it is not copied.
///
/// The storage is admitted first, against the isolate quota and the allocator, so a refusal is
/// `Err(HeapErr::SystemLimit)` before any byte moves and no copy of the subject exists
/// outside accounted storage. `Ok(None)` means there is nothing to keep: the binary is not a
/// whole-byte binary the root covers, or it is short enough that
/// [`read_binary_any_offset_in_heap`] inlines it, or it can be borrowed.
pub fn keep_long_window_in_heap(
    heap: &HeapMut<'_>,
    raw: RawWord,
) -> Result<Option<KeptBytes>, HeapErr> {
    let Some(window) = WholeByteWindow::in_heap(heap, raw) else {
        return Ok(None);
    };
    if window.byte_len <= ON_HEAP_BIN_LIMIT || window.checked_len(heap.bins).is_none() {
        return Ok(None);
    }
    let shift = window.bit_off_rem;
    let Some(hdr) = window.root_tail.first().map(|word| word.0) else {
        return Ok(None);
    };
    let total = RawWord::header_payload(hdr);
    let source = match hdr & HDR_SUBTAG_MASK {
        HDR_HEAP_BIN => window
            .root_tail
            .get(1..1 + total.div_ceil(8))
            .map(KeepSource::Packed),
        HDR_REFC_BIN if shift != 0 => window
            .root_tail
            .get(1)
            .and_then(|id| heap.bins.get_slice(id.0 as u32, total))
            .map(KeepSource::Bytes),
        _ => None,
    };
    let Some(source) = source else {
        return Ok(None);
    };
    if let Some(false) =
        crate::quota::with_current_isolate_quota(|quota| quota.check_total_bytes(window.byte_len))
    {
        return Err(HeapErr::SystemLimit);
    }
    let mut kept: KeptBytes = Vec::new_in(OriginAlloc::new());
    kept.try_reserve_exact(window.byte_len)
        .map_err(|_| HeapErr::SystemLimit)?;
    kept.extend(
        (window.byte_off..window.byte_off + window.byte_len).map(|at| {
            if shift == 0 {
                source.byte(at)
            } else {
                join_shifted(source.byte(at), source.byte(at + 1), shift)
            }
        }),
    );
    Ok(Some(kept))
}

/// Where [`keep_long_window_in_heap`] reads a root's bytes from.
enum KeepSource<'a> {
    /// The data words of a heap binary.
    Packed(&'a [RawWord]),
    /// The off-heap bytes of a reference-counted binary.
    Bytes(&'a [u8]),
}

impl KeepSource<'_> {
    /// Byte `at`, which the caller has checked the root covers.
    #[inline]
    fn byte(&self, at: usize) -> u8 {
        match self {
            Self::Packed(words) => words[at / 8].0.to_le_bytes()[at % 8],
            Self::Bytes(bytes) => bytes[at],
        }
    }
}

/// [`read_binary_any_offset`] for a binary of at most `max_bytes` bytes. A longer binary is
/// `Err(HeapErr::SystemLimit)`, refused before any of its bytes are realigned; `Ok(None)` is a
/// term that is not a whole-byte binary.
pub fn read_binary_any_offset_capped<'a, 'turn>(
    read: &'a TurnRead<'a, 'turn>,
    word: BrandWord<'turn>,
    max_bytes: usize,
) -> Result<Option<BinView<'a>>, HeapErr> {
    match read_whole_byte_len(read, word) {
        None => Ok(None),
        Some(len) if len > max_bytes => Err(HeapErr::SystemLimit),
        Some(_) => Ok(read_binary_any_offset(read, word)),
    }
}

/// Reads bytes `from..from + len` of the binary [`read_binary_any_offset`] accepts, realigning
/// only that range. Returns `None` when the range extends past the binary, and for any range of a
/// binary its root does not cover.
pub fn read_binary_range_any_offset<'a, 'turn>(
    read: &'a TurnRead<'a, 'turn>,
    word: BrandWord<'turn>,
    from: usize,
    len: usize,
) -> Option<BinView<'a>> {
    WholeByteWindow::in_turn(read, word)?
        .range(read.bins(), from, len)?
        .read(read.bins())
}

/// [`read_binary_range_any_offset`] over a live heap, including terms in its overflow space.
pub fn read_binary_range_any_offset_in_heap<'a>(
    heap: &'a HeapMut<'_>,
    raw: RawWord,
    from: usize,
    len: usize,
) -> Option<BinView<'a>> {
    WholeByteWindow::in_heap(heap, raw)?
        .range(heap.bins, from, len)?
        .read(heap.bins)
}

/// Reads the `byte_len` bytes that start `bit_off_rem` bits (`0..8`) past byte `byte_off` of the
/// root binary `root`, for callers that decoded the window themselves (such as from a match
/// context's cursor).
pub fn read_root_window_in_heap<'a>(
    heap: &'a HeapMut<'_>,
    root: RawWord,
    byte_off: usize,
    bit_off_rem: u8,
    byte_len: usize,
) -> Option<BinView<'a>> {
    debug_assert!(bit_off_rem < 8);
    WholeByteWindow {
        root_tail: heap.object_tail(root, TAG_BOXED)?,
        byte_off,
        bit_off_rem,
        byte_len,
    }
    .read(heap.bins)
}

/// Copies the binary [`read_binary_any_offset`] accepts into a `Vec`.
pub fn read_binary_bytes_any_offset<'a, 'turn>(
    read: &'a TurnRead<'a, 'turn>,
    word: BrandWord<'turn>,
) -> Option<Vec<u8>> {
    read_binary_any_offset(read, word).map(BinView::into_vec)
}

/// Extracts up to `64` bits big-endian from any binary or bitstring window.
///
/// Validates that `word` is a readable `HeapBin`, `RefcBin`, or `SubBin`, `bit_count <= 64`,
/// and `bit_pos + bit_count <= avail_bits` (including when `bit_count == 0`, which returns
/// `Some(0)` only for an in-bounds position on a valid readable binary).
pub fn read_bits_be_u64<'a, 'turn>(
    read: &'a TurnRead<'a, 'turn>,
    word: BrandWord<'turn>,
    bit_pos: usize,
    bit_count: usize,
) -> Option<u64> {
    if bit_count > 64 {
        return None;
    }
    let tail = read.object_slice(word.raw(), TAG_BOXED)?;
    let hdr = tail.first()?.0;
    let (orig_tail, base_bit_off, avail_bits) = match hdr & HDR_SUBTAG_MASK {
        HDR_HEAP_BIN | HDR_REFC_BIN => {
            let len = RawWord::header_payload(hdr);
            (tail, 0usize, len.checked_mul(8)?)
        }
        HDR_SUB_BIN => {
            let sub = tail.get(..4)?;
            let (bit_len_rem, bit_off_rem) = RawWord::sub_bin_rem_bits(hdr);
            let orig_tail = read.object_slice(sub[1], TAG_BOXED)?;
            let base = (sub[2].0 as usize)
                .checked_mul(8)?
                .checked_add(usize::from(bit_off_rem))?;
            let total = (sub[3].0 as usize)
                .checked_mul(8)?
                .checked_add(usize::from(bit_len_rem))?;
            (orig_tail, base, total)
        }
        _ => return None,
    };
    if bit_pos.checked_add(bit_count)? > avail_bits {
        return None;
    }
    let first_bit = base_bit_off.checked_add(bit_pos)?;
    let end_bit = first_bit.checked_add(bit_count)?;
    if bit_count == 0 {
        let root_len = validate_root_bin_tail(orig_tail, read.bins())?;
        return (first_bit <= root_len.checked_mul(8)?).then_some(0);
    }
    let start_byte = first_bit >> 3;
    let end_byte = end_bit.div_ceil(8);
    let span =
        extract_bytes_from_root_tail(orig_tail, read.bins(), start_byte, end_byte - start_byte)?;
    let slice = span.as_slice();
    let rel_start = first_bit & 7;
    let mut acc: u64 = 0;
    for i in 0..bit_count {
        let rel_bit = rel_start + i;
        let byte = *slice.get(rel_bit >> 3)?;
        let bit = (byte >> (7 - (rel_bit & 7))) & 1;
        acc = (acc << 1) | (bit as u64);
    }
    Some(acc)
}

fn validate_root_bin_tail(orig_tail: &[RawWord], bins: &OffHeapBinTable) -> Option<usize> {
    let hdr = orig_tail.first()?.0;
    let total = RawWord::header_payload(hdr);
    match hdr & HDR_SUBTAG_MASK {
        HDR_HEAP_BIN => {
            let data_words = total.div_ceil(8);
            let _ = orig_tail.get(1..1 + data_words)?;
            Some(total)
        }
        HDR_REFC_BIN => {
            let bin_id = orig_tail.get(1)?.0 as u32;
            let _ = bins.get_slice(bin_id, total)?;
            Some(total)
        }
        _ => None,
    }
}

pub(crate) fn extract_bytes_from_root_tail<'a>(
    orig_tail: &'a [RawWord],
    bins: &'a OffHeapBinTable,
    byte_off: usize,
    byte_len: usize,
) -> Option<BinView<'a>> {
    let hdr = orig_tail.first()?.0;
    let end = byte_off.checked_add(byte_len)?;
    match hdr & HDR_SUBTAG_MASK {
        HDR_HEAP_BIN => {
            if end > RawWord::header_payload(hdr) {
                return None;
            }
            unpack_heap_bin_tail(orig_tail, byte_off, byte_len)
        }
        HDR_REFC_BIN => {
            let total = RawWord::header_payload(hdr);
            if end > total {
                return None;
            }
            let bin_id = orig_tail.get(1)?.0 as u32;
            let full = bins.get_slice(bin_id, total)?;
            Some(BinView::Borrowed(full.get(byte_off..end)?))
        }
        _ => None,
    }
}

fn unpack_heap_bin_tail<'a>(
    orig_tail: &[RawWord],
    byte_off: usize,
    byte_len: usize,
) -> Option<BinView<'a>> {
    let total = RawWord::header_payload(orig_tail.first()?.0);
    let end = byte_off.checked_add(byte_len)?;
    if end > total {
        return None;
    }
    let data_words = total.div_ceil(8);
    let words = orig_tail.get(1..1 + data_words)?;
    if byte_len <= ON_HEAP_BIN_LIMIT {
        let mut out = [0u8; ON_HEAP_BIN_LIMIT];
        unpack_packed_bytes(words, byte_off, &mut out[..byte_len])?;
        Some(BinView::Inline {
            buf: out,
            len: byte_len as u8,
        })
    } else {
        Some(BinView::Owned(copy_packed_byte_range(
            words, byte_off, end,
        )?))
    }
}

/// Fills `dst` with the packed bytes that start at byte `byte_off` of `words`.
#[inline]
fn unpack_packed_bytes(words: &[RawWord], byte_off: usize, dst: &mut [u8]) -> Option<()> {
    if dst.is_empty() {
        return Some(());
    }
    let end = byte_off.checked_add(dst.len())?;
    let first_word = byte_off / 8;
    let mut pos = 0usize;
    for (i, word) in words.get(first_word..end.div_ceil(8))?.iter().enumerate() {
        let base = (first_word + i) * 8;
        let lo = byte_off.saturating_sub(base);
        let hi = (end - base).min(8);
        let chunk = &word.0.to_le_bytes()[lo..hi];
        dst[pos..pos + chunk.len()].copy_from_slice(chunk);
        pos += chunk.len();
    }
    Some(())
}

pub(crate) fn copy_packed_byte_range(
    words: &[RawWord],
    start: usize,
    end: usize,
) -> Option<Vec<u8>> {
    let len = end.checked_sub(start)?;
    let first_word = start / 8;
    let words = words.get(first_word..end.div_ceil(8))?;
    let mut out = Vec::with_capacity(len);
    for (i, word) in words.iter().enumerate() {
        let base = (first_word + i) * 8;
        let lo = start.saturating_sub(base);
        let hi = (end - base).min(8);
        out.extend_from_slice(&word.0.to_le_bytes()[lo..hi]);
    }
    Some(out)
}

/// Error from a binary-key map lookup.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum MapLookupErr {
    NotAMap,
    Corrupt,
}

/// Checked comparison of a `RawWord` against a byte slice `target`.
///
/// Returns `Ok(true)` when `raw` is a readable binary whose bytes equal `target`,
/// `Ok(false)` for non-binary terms (including atoms, integers, tuples, match contexts,
/// non-byte bitstrings) and for binaries of a different length, and `Err(Corrupt)` only
/// for a binary header whose backing is unreadable or truncated.
pub fn binary_eq_bytes(
    read: &TurnRead<'_, '_>,
    raw: RawWord,
    target: &[u8],
) -> Result<bool, MapLookupErr> {
    let Some(tail) = read.object_slice(raw, TAG_BOXED) else {
        if raw.tag() == TAG_BOXED || raw.as_overflow_ref().is_some_and(|(t, _)| t == TAG_BOXED) {
            return Err(MapLookupErr::Corrupt);
        }
        return Ok(false);
    };
    let Some(&hdr_w) = tail.first() else {
        return Err(MapLookupErr::Corrupt);
    };
    let hdr = hdr_w.0;
    match hdr & HDR_SUBTAG_MASK {
        HDR_HEAP_BIN => {
            let byte_len = RawWord::header_payload(hdr);
            if byte_len != target.len() {
                return Ok(false);
            }
            if byte_len == 0 {
                return Ok(true);
            }
            let data_words = byte_len.div_ceil(8);
            let Some(words) = tail.get(1..1 + data_words) else {
                return Err(MapLookupErr::Corrupt);
            };
            Ok(heap_bin_words_eq_bytes(words, byte_len, target))
        }
        HDR_REFC_BIN => {
            let byte_len = RawWord::header_payload(hdr);
            if byte_len != target.len() {
                return Ok(false);
            }
            let bin_id = tail
                .get(1)
                .and_then(|w| u32::try_from(w.0).ok())
                .ok_or(MapLookupErr::Corrupt)?;
            let Some(slice) = read.bins().get_slice(bin_id, byte_len) else {
                return Err(MapLookupErr::Corrupt);
            };
            Ok(slice == target)
        }
        HDR_SUB_BIN => {
            let Some(sub) = tail.get(..4) else {
                return Err(MapLookupErr::Corrupt);
            };
            let (bit_len_rem, bit_off_rem) = RawWord::sub_bin_rem_bits(hdr);
            if bit_len_rem != 0 {
                return Ok(false);
            }
            let byte_len = sub[3].0 as usize;
            if byte_len != target.len() {
                return Ok(false);
            }
            let root_raw = sub[1];
            let byte_off = sub[2].0 as usize;
            let Some(root_tail) = read.object_slice(root_raw, TAG_BOXED) else {
                return Err(MapLookupErr::Corrupt);
            };
            if bit_off_rem == 0 {
                binary_eq_bytes_aligned_root(root_tail, read.bins(), byte_off, target)
            } else {
                binary_eq_bytes_shifted_root(root_tail, read.bins(), byte_off, bit_off_rem, target)
            }
        }
        _ => Ok(false),
    }
}

fn heap_bin_words_eq_bytes(words: &[RawWord], byte_len: usize, target: &[u8]) -> bool {
    debug_assert_eq!(byte_len, target.len());
    let (chunks, rem) = target.as_chunks::<8>();
    for (word, chunk) in words.iter().zip(chunks.iter()) {
        if word.0.to_le_bytes() != *chunk {
            return false;
        }
    }
    if !rem.is_empty() {
        let Some(last_word) = words.get(chunks.len()) else {
            return false;
        };
        let le = last_word.0.to_le_bytes();
        if le[..rem.len()] != *rem {
            return false;
        }
    }
    true
}

fn binary_eq_bytes_aligned_root(
    root_tail: &[RawWord],
    bins: &OffHeapBinTable,
    byte_off: usize,
    target: &[u8],
) -> Result<bool, MapLookupErr> {
    let Some(&hdr_w) = root_tail.first() else {
        return Err(MapLookupErr::Corrupt);
    };
    let hdr = hdr_w.0;
    let root_len = RawWord::header_payload(hdr);
    let end = byte_off
        .checked_add(target.len())
        .ok_or(MapLookupErr::Corrupt)?;
    if end > root_len {
        return Err(MapLookupErr::Corrupt);
    }
    match hdr & HDR_SUBTAG_MASK {
        HDR_HEAP_BIN => {
            let data_words = root_len.div_ceil(8);
            let Some(words) = root_tail.get(1..1 + data_words) else {
                return Err(MapLookupErr::Corrupt);
            };
            let first_word = byte_off / 8;
            let lo_off = byte_off % 8;
            for (idx, &byte) in target.iter().enumerate() {
                let pos = lo_off + idx;
                let Some(word) = words.get(first_word + pos / 8) else {
                    return Err(MapLookupErr::Corrupt);
                };
                if word.0.to_le_bytes()[pos % 8] != byte {
                    return Ok(false);
                }
            }
            Ok(true)
        }
        HDR_REFC_BIN => {
            let bin_id = root_tail
                .get(1)
                .and_then(|w| u32::try_from(w.0).ok())
                .ok_or(MapLookupErr::Corrupt)?;
            let Some(full) = bins.get_slice(bin_id, root_len) else {
                return Err(MapLookupErr::Corrupt);
            };
            Ok(full.get(byte_off..end).is_some_and(|s| s == target))
        }
        _ => Err(MapLookupErr::Corrupt),
    }
}

fn binary_eq_bytes_shifted_root(
    root_tail: &[RawWord],
    bins: &OffHeapBinTable,
    byte_off: usize,
    bit_off_rem: u8,
    target: &[u8],
) -> Result<bool, MapLookupErr> {
    let Some(&hdr_w) = root_tail.first() else {
        return Err(MapLookupErr::Corrupt);
    };
    let hdr = hdr_w.0;
    let root_len = RawWord::header_payload(hdr);
    let span = target.len().checked_add(1).ok_or(MapLookupErr::Corrupt)?;
    let end = byte_off.checked_add(span).ok_or(MapLookupErr::Corrupt)?;
    if end > root_len {
        return Err(MapLookupErr::Corrupt);
    }
    match hdr & HDR_SUBTAG_MASK {
        HDR_HEAP_BIN => {
            let data_words = root_len.div_ceil(8);
            let Some(words) = root_tail.get(1..1 + data_words) else {
                return Err(MapLookupErr::Corrupt);
            };
            for (idx, &expected) in target.iter().enumerate() {
                let at = byte_off + idx;
                let hi = heap_bin_byte(words, at)?;
                let lo = heap_bin_byte(words, at + 1)?;
                if join_shifted(hi, lo, bit_off_rem) != expected {
                    return Ok(false);
                }
            }
            Ok(true)
        }
        HDR_REFC_BIN => {
            let bin_id = root_tail
                .get(1)
                .and_then(|w| u32::try_from(w.0).ok())
                .ok_or(MapLookupErr::Corrupt)?;
            let Some(full) = bins.get_slice(bin_id, root_len) else {
                return Err(MapLookupErr::Corrupt);
            };
            let src = full.get(byte_off..end).ok_or(MapLookupErr::Corrupt)?;
            for (pair, &expected) in src.array_windows::<2>().zip(target.iter()) {
                if join_shifted(pair[0], pair[1], bit_off_rem) != expected {
                    return Ok(false);
                }
            }
            Ok(true)
        }
        _ => Err(MapLookupErr::Corrupt),
    }
}

fn heap_bin_byte(words: &[RawWord], at: usize) -> Result<u8, MapLookupErr> {
    words
        .get(at / 8)
        .map(|w| w.0.to_le_bytes()[at % 8])
        .ok_or(MapLookupErr::Corrupt)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::quota::{IsolateMemoryQuota, IsolateQuotaAccount, with_isolate_quota};
    use crate::region::RegionOwner;

    fn bytes_of(heap: &HeapMut<'_>, bin: RawWord) -> Vec<u8> {
        read_byte_aligned_in_heap(heap, bin).unwrap().into_vec()
    }

    /// A filled binary holds exactly what `fill` reported, whichever shape it takes, and a
    /// buffer written in part is a sub-binary of the whole rather than a reallocation.
    #[test]
    fn filled_binaries_hold_the_reported_prefix() {
        let mut owner = RegionOwner::with_capacity(256, 256);
        owner
            .with_heap_mut(|heap| {
                for (capacity, written) in [
                    (10, 10),
                    (10, 4),
                    (200, 200),
                    (200, 100),
                    (200, 30),
                    (200, 0),
                ] {
                    let bin = try_alloc_binary_filled(heap, capacity, 0, |buf| {
                        assert_eq!(buf, vec![0; capacity]);
                        buf[..written].fill(9);
                        written
                    })
                    .unwrap();
                    assert_eq!(bytes_of(heap, bin), vec![9; written]);
                }
                let partial = try_alloc_binary_filled(heap, 1024, 0, |_| 128).unwrap();
                assert_eq!(bitstring_referenced_byte_size_raw(heap, partial), Ok(128));
            })
            .unwrap();
    }

    /// A result that does not fit the young heap is reserved room before `fill` runs, so
    /// publishing it afterwards allocates nothing that can fail.
    #[test]
    fn filled_binary_in_a_full_young_heap_spills_to_reserved_overflow() {
        let mut owner = RegionOwner::with_capacity(4, 0);
        owner
            .with_heap_mut(|heap| {
                assert!(heap.young.len() - heap.young_top < INLINE_BIN_WORDS);
                let bin = try_alloc_binary_filled(heap, 200, 0, |buf| {
                    buf[..100].fill(5);
                    100
                })
                .unwrap();
                assert!(heap.has_overflow());
                assert_eq!(bytes_of(heap, bin), vec![5; 100]);
            })
            .unwrap();
    }

    /// A long bit-shifted binary is realigned once into process-owned storage that is
    /// admitted before any byte moves; a short, aligned or non-binary term has nothing to keep.
    #[test]
    fn a_long_shifted_binary_is_realigned_once_into_admitted_storage() {
        let text: Vec<u8> = (0..200u32).map(|i| (i * 7 + 1) as u8).collect();
        // The same bytes `text` holds, three bits into a parent binary.
        let mut parent = vec![text[0] >> 3];
        parent.extend(text.windows(2).map(|w| (w[0] << 5) | (w[1] >> 3)));
        parent.push(text[text.len() - 1] << 5);
        let mut owner = RegionOwner::with_capacity(256, 256);
        owner
            .with_heap_mut(|heap| {
                let bin = alloc_binary_raw(heap, &parent);
                let shifted = extract_otp_bitstring_raw(heap, bin, 3, text.len() * 8).unwrap();
                let kept = keep_long_window_in_heap(heap, shifted).unwrap().unwrap();
                assert_eq!(kept.as_slice(), text);

                let short = extract_otp_bitstring_raw(heap, bin, 3, 40 * 8).unwrap();
                for none in [bin, short, RawWord::small(1)] {
                    assert_eq!(keep_long_window_in_heap(heap, none), Ok(None));
                }

                let tight = IsolateQuotaAccount::new(IsolateMemoryQuota {
                    max_total_bytes: 100,
                    ..IsolateMemoryQuota::default()
                });
                let refused =
                    with_isolate_quota(Some(&tight), || keep_long_window_in_heap(heap, shifted));
                assert_eq!(refused, Err(HeapErr::SystemLimit));
            })
            .unwrap();
    }

    /// A long window of a packed heap binary, the shape of a BEAM literal, is copied once into
    /// admitted storage whether it is shifted or byte-aligned; a window the reader can borrow
    /// from an off-heap binary is left alone.
    #[test]
    fn a_long_packed_literal_window_is_kept_once_into_admitted_storage() {
        let text: Vec<u8> = (0..200u32).map(|i| (i * 11 + 5) as u8).collect();
        let mut parent = vec![text[0] >> 3];
        parent.extend(text.windows(2).map(|w| (w[0] << 5) | (w[1] >> 3)));
        parent.push(text[text.len() - 1] << 5);
        let mut owner = RegionOwner::with_capacity(256, 256);
        owner
            .with_heap_mut(|heap| {
                let literal = heap.overflow_mut().alloc_heap_bin(&text);
                let kept = keep_long_window_in_heap(heap, literal).unwrap().unwrap();
                assert_eq!(kept.as_slice(), text);
                let tail = extract_otp_bitstring_raw(heap, literal, 8 * 7, 8 * 100).unwrap();
                let kept = keep_long_window_in_heap(heap, tail).unwrap().unwrap();
                assert_eq!(kept.as_slice(), &text[7..107]);

                let packed_parent = heap.overflow_mut().alloc_heap_bin(&parent);
                let shifted =
                    extract_otp_bitstring_raw(heap, packed_parent, 3, text.len() * 8).unwrap();
                let kept = keep_long_window_in_heap(heap, shifted).unwrap().unwrap();
                assert_eq!(kept.as_slice(), text);

                let off_heap = alloc_binary_raw(heap, &text);
                assert_eq!(keep_long_window_in_heap(heap, off_heap), Ok(None));

                let tight = IsolateQuotaAccount::new(IsolateMemoryQuota {
                    max_total_bytes: 100,
                    ..IsolateMemoryQuota::default()
                });
                let refused =
                    with_isolate_quota(Some(&tight), || keep_long_window_in_heap(heap, literal));
                assert_eq!(refused, Err(HeapErr::SystemLimit));
            })
            .unwrap();
    }

    /// Growing the off-heap table is admitted with the buffer, so a refusal for the table's
    /// room happens before `fill` runs and not after the input is consumed.
    #[test]
    fn filled_binary_admits_off_heap_table_growth_before_filling() {
        let quota = IsolateQuotaAccount::new(IsolateMemoryQuota {
            max_total_bytes: 1100,
            ..IsolateMemoryQuota::default()
        });
        let mut owner = RegionOwner::with_capacity(256, 256);
        let (refused, _) = with_isolate_quota(Some(&quota), || {
            owner
                .with_heap_mut(|heap| {
                    assert!(heap.bins.growth_bytes() > 100);
                    let mut ran = false;
                    let refused = try_alloc_binary_filled(heap, 1000, 0, |_| {
                        ran = true;
                        0
                    });
                    assert!(!ran, "the table's room is admitted before the fill");
                    refused
                })
                .unwrap()
        });
        assert_eq!(refused, Err(HeapErr::SystemLimit));
    }

    /// Words the caller asks for beside the result are reserved before `fill` runs, even for a
    /// result that fills the inline limit.
    #[test]
    fn filled_binary_reserves_the_callers_extra_words() {
        let mut owner = RegionOwner::with_capacity(INLINE_BIN_WORDS + 3, 0);
        owner
            .with_heap_mut(|heap| {
                let bin = try_alloc_binary_filled(heap, 64, 3, |buf| {
                    buf.fill(1);
                    64
                })
                .unwrap();
                heap.alloc_tuple2(RawWord::small(1), bin);
                assert!(!heap.has_overflow());
            })
            .unwrap();
    }

    #[test]
    fn extract_bitstring_copies_small_slices_independently_with_exact_payload() {
        let mut owner = RegionOwner::with_capacity(256, 256);
        let payload: Vec<u8> = (0..120u8).collect();
        let (refc, _) = owner
            .with_heap_mut(|h| alloc_binary_raw(h, &payload))
            .unwrap();
        let before = owner.allocated_words();
        let (extracted, _) = owner
            .with_heap_mut(|h| extract_otp_bitstring_raw(h, refc, 3, 29))
            .unwrap();
        let extracted = extracted.unwrap();
        assert!(owner.allocated_words() > before);
        let ((win, ref_sz), _) = owner
            .with_heap_mut(|h| {
                (
                    unwrap_bit_window_in_heap(h, extracted),
                    bitstring_referenced_byte_size_raw(h, extracted).unwrap(),
                )
            })
            .unwrap();
        assert_eq!(win.map(|(_, _, bit_len)| bit_len), Some(29));
        // <= 512-bit extraction copies into an independent HeapBin, not retaining the 120 B RefcBin.
        assert_eq!(ref_sz, 3);
        let expected = ((u32::from_be_bytes([0, 1, 2, 3]) << 3) >> 3) as u64;
        owner
            .with_turn_read(extracted, |read, bw| {
                assert_eq!(offheap_buffer_ptr(read, bw), None);
                assert_eq!(read_bits_be_u64(read, bw, 0, 29), Some(expected));
            })
            .unwrap();
    }

    #[test]
    fn read_binary_range_extracts_only_the_requested_bytes() {
        let mut owner = RegionOwner::with_capacity(256, 256);
        let payload: Vec<u8> = (0..120u8).collect();
        let ((refc, sub, small), _) = owner
            .with_heap_mut(|heap| {
                let refc = alloc_binary_raw(heap, &payload);
                let sub = sub_binary_slice_raw(heap, refc, 10, 100).unwrap();
                (refc, sub, alloc_binary_raw(heap, &payload[..40]))
            })
            .unwrap();
        owner
            .with_turn_read(refc, |read, refc_bw| {
                let view = read_binary_range(read, refc_bw, 5, 50).unwrap();
                assert!(matches!(view, BinView::Borrowed(_)));
                assert_eq!(view.as_slice(), &payload[5..55]);
                let sub_bw = read.brand(sub);
                let view = read_binary_range(read, sub_bw, 90, 10).unwrap();
                assert_eq!(view.as_slice(), &payload[100..110]);
                assert!(read_binary_range(read, sub_bw, 91, 10).is_none());
                let small_bw = read.brand(small);
                let view = read_binary_range(read, small_bw, 33, 7).unwrap();
                assert_eq!(view.as_slice(), &payload[33..40]);
                assert!(read_binary_range(read, small_bw, 40, 0).is_some());
                assert!(read_binary_range(read, small_bw, 41, 0).is_none());
            })
            .unwrap();
    }

    #[test]
    fn subslice_range_subbin_and_writable_bin_bs_append_preserve_zero_copy() {
        let mut owner = RegionOwner::with_capacity(256, 256);
        let payload: Vec<u8> = (0..120u8).collect();
        let (refc_raw, _) = owner
            .with_heap_mut(|heap| alloc_binary_raw(heap, &payload))
            .unwrap();

        let (sub_raw, _) = owner
            .with_heap_mut(|heap| {
                let backing = heap.bins.get_slice(0, payload.len()).unwrap().to_owned();
                let unrelated = [1u8, 2, 3];
                assert_eq!(
                    sub_binary_from_borrowed_subslice(heap, refc_raw, &backing, &unrelated),
                    Err(HeapErr::BadArg)
                );
                let parsed = &backing[16..48];
                sub_binary_from_borrowed_subslice(heap, refc_raw, &backing, parsed).unwrap()
            })
            .unwrap();

        owner
            .with_turn_read(sub_raw, |read, sub_bw| {
                let refc_bw = read.brand(refc_raw);
                assert_eq!(
                    read_binary(read, sub_bw).unwrap().as_slice(),
                    &payload[16..48]
                );
                assert_eq!(
                    offheap_buffer_ptr(read, sub_bw),
                    offheap_buffer_ptr(read, refc_bw)
                );
            })
            .unwrap();

        // Verify amortized O(1) in-place `WritableBin` `bs_append` + fork immutability!
        let ((b0, b1, b2_fork), _) = owner
            .with_heap_mut(|heap| {
                let b0 = alloc_writable_bin_raw(heap, b"hello", 128);
                let b1 = bs_append_bytes_raw(heap, b0, b" world").unwrap();
                // Appending to older snapshot `b0` forks without mutating `b1`!
                let b2_fork = bs_append_bytes_raw(heap, b0, b"!").unwrap();
                (b0, b1, b2_fork)
            })
            .unwrap();

        owner
            .with_turn_read(b1, |read, bw1| {
                let bw0 = read.brand(b0);
                let bw2 = read.brand(b2_fork);
                assert_eq!(read_binary(read, bw0).unwrap().as_slice(), b"hello");
                assert_eq!(read_binary(read, bw1).unwrap().as_slice(), b"hello world");
                assert_eq!(read_binary(read, bw2).unwrap().as_slice(), b"hello!");
                // `b0` and `b1` share the exact same underlying buffer pointer!
                assert_eq!(offheap_buffer_ptr(read, bw0), offheap_buffer_ptr(read, bw1));
                assert_ne!(offheap_buffer_ptr(read, bw1), offheap_buffer_ptr(read, bw2));
            })
            .unwrap();
    }

    #[test]
    fn bs_append_fork_enforces_offheap_binary_quota_and_preserves_snapshots() {
        let quota = IsolateQuotaAccount::new(IsolateMemoryQuota {
            max_binary_bytes: 200,
            ..IsolateMemoryQuota::default()
        });
        let mut owner = RegionOwner::with_capacity(256, 256);
        let (b0, b1) = with_isolate_quota(Some(&quota), || {
            let ((b0, b1), _) = owner
                .with_heap_mut(|heap| {
                    let b0 = alloc_writable_bin_raw(heap, b"hello", 128);
                    let b1 = bs_append_bytes_raw(heap, b0, b" world").unwrap();
                    // Forking from older snapshot `b0` requires at least 128 B more (total 256 > 200).
                    assert_eq!(
                        bs_append_bytes_raw(heap, b0, b"!"),
                        Err(HeapErr::SystemLimit)
                    );
                    (b0, b1)
                })
                .unwrap();
            (b0, b1)
        });
        assert_eq!(owner.offheap_bin_count(), 1);
        owner
            .with_turn_read(b1, |read, bw1| {
                let bw0 = read.brand(b0);
                assert_eq!(read_binary(read, bw0).unwrap().as_slice(), b"hello");
                assert_eq!(read_binary(read, bw1).unwrap().as_slice(), b"hello world");
            })
            .unwrap();
    }

    /// A refused result never runs `fill`, so the input it would consume stays where it was;
    /// an admitted one keeps only the prefix `fill` wrote, inline or off-heap.
    #[test]
    fn filled_binary_admits_storage_before_filling_and_keeps_the_written_prefix() {
        let quota = IsolateQuotaAccount::new(IsolateMemoryQuota {
            max_binary_bytes: 400,
            ..IsolateMemoryQuota::default()
        });
        let mut owner = RegionOwner::with_capacity(256, 256);
        let ((refused, filled), _) = with_isolate_quota(Some(&quota), || {
            owner
                .with_heap_mut(|heap| {
                    let mut ran = false;
                    let refused = try_alloc_binary_filled(heap, 1024, 0, |_| {
                        ran = true;
                        0
                    });
                    assert!(!ran, "storage is admitted before the fill");
                    let large = try_alloc_binary_filled(heap, 150, 0, |dst| {
                        dst[..100].fill(7);
                        100
                    })
                    .unwrap();
                    let small = try_alloc_binary_filled(heap, 150, 0, |dst| {
                        dst[..3].copy_from_slice(b"abc");
                        3
                    })
                    .unwrap();
                    (refused, (large, small))
                })
                .unwrap()
        });
        assert_eq!(refused, Err(HeapErr::SystemLimit));
        owner
            .with_turn_read(filled.0, |read, large| {
                let small = read.brand(filled.1);
                assert_eq!(read_binary(read, large).unwrap().as_slice(), [7; 100]);
                assert_eq!(read_binary(read, small).unwrap().as_slice(), b"abc");
            })
            .unwrap();
    }

    #[test]
    fn read_binary_bytes_any_offset_and_zero_width_read_bits_validate_inputs() {
        let mut owner = RegionOwner::with_capacity(256, 256);
        let payload: Vec<u8> = (0..100u8).collect();
        let ((refc, shifted, empty_shifted), _) = owner
            .with_heap_mut(|heap| {
                let refc = alloc_binary_raw(heap, &payload);
                let shifted = sub_bitstring_slice_raw(heap, refc, 3, 24).unwrap();
                let empty_shifted = sub_bitstring_slice_raw(heap, refc, 3, 0).unwrap();
                (refc, shifted, empty_shifted)
            })
            .unwrap();

        let expected: Vec<u8> = (0..3)
            .map(|i| (payload[i] << 3) | (payload[i + 1] >> 5))
            .collect();
        owner
            .with_turn_read(shifted, |read, bw| {
                assert!(read_binary(read, bw).is_none());
                assert_eq!(read_binary_bytes_any_offset(read, bw), Some(expected));
                assert_eq!(
                    read_binary_bytes_any_offset(read, read.brand(empty_shifted)),
                    Some(Vec::new())
                );
                // Zero-width read validates term type and bit bounds.
                assert_eq!(read_bits_be_u64(read, bw, 0, 0), Some(0));
                assert_eq!(read_bits_be_u64(read, bw, 24, 0), Some(0));
                assert_eq!(read_bits_be_u64(read, bw, 25, 0), None);
                assert_eq!(
                    read_bits_be_u64(read, read.brand(RawWord::small(7)), 0, 0),
                    None
                );
                assert_eq!(read_bits_be_u64(read, read.brand(refc), 800, 0), Some(0));
                assert_eq!(read_bits_be_u64(read, read.brand(refc), 801, 0), None);
            })
            .unwrap();
    }

    /// The bytes a window `shift` bits into `root` holds.
    fn realigned(root: &[u8], shift: u32) -> Vec<u8> {
        root.array_windows::<2>()
            .map(|&[hi, lo]| (u16::from_be_bytes([hi, lo]) << shift).to_be_bytes()[0])
            .collect()
    }

    /// A young space holding one `SubBin` at word 0 over the `HeapBin` `root` at word 4. A
    /// `HeapBin` root above 64 bytes is the shape of a literal.
    fn sub_bin_over_heap_bin(
        root: &[u8],
        (bit_len_rem, bit_off_rem): (u8, u8),
        byte_off: usize,
        byte_len: usize,
    ) -> Vec<RawWord> {
        let mut words = vec![
            RawWord::sub_bin_header(bit_len_rem, bit_off_rem),
            RawWord::direct(TAG_BOXED, SPACE_YOUNG, 4),
            RawWord(byte_off as u64),
            RawWord(byte_len as u64),
            RawWord::heap_bin_header(root.len()),
        ];
        words.resize(5 + root.len().div_ceil(8), RawWord(0));
        pack_bytes_le_into_slice(&mut words[5..], root);
        words
    }

    /// Reads the `SubBin` at word 0 of `words` with each whole-byte reader.
    fn read_crafted<R>(
        words: &[RawWord],
        f: impl for<'a> FnOnce(Option<usize>, Option<BinView<'a>>) -> R,
    ) -> R {
        let bins = OffHeapBinTable::default();
        let read = TurnRead::new([words, &[], &[], &[]], &bins);
        let word = read.brand(RawWord::direct(TAG_BOXED, SPACE_YOUNG, 0));
        f(
            read_whole_byte_len(&read, word),
            read_binary_any_offset(&read, word),
        )
    }

    #[test]
    fn any_offset_readers_realign_heap_and_refc_roots() {
        let payload: Vec<u8> = (0..200u8).map(|b| b.wrapping_mul(37) ^ 0x5A).collect();
        let mut owner = RegionOwner::with_capacity(256, 256);
        for shift in [1u8, 3, 7] {
            // 64 bytes is the last length read inline; its source span is 65 bytes.
            for byte_len in [1, 8, 63, 64, 65, 150] {
                let expected = &realigned(&payload[5..], u32::from(shift))[..byte_len];
                let inline = byte_len <= ON_HEAP_BIN_LIMIT;

                let words = sub_bin_over_heap_bin(&payload, (0, shift), 5, byte_len);
                read_crafted(&words, |len, view| {
                    let view = view.unwrap();
                    assert_eq!(len, Some(byte_len));
                    assert_eq!(view.as_slice(), expected);
                    assert_eq!(matches!(view, BinView::Inline { .. }), inline);
                });

                let (shifted, _) = owner
                    .with_heap_mut(|heap| {
                        let refc = alloc_binary_raw(heap, &payload);
                        let bit_off = 5 * 8 + usize::from(shift);
                        let sub = sub_bitstring_slice_raw(heap, refc, bit_off, byte_len * 8);
                        let sub = sub.unwrap();
                        let view = read_binary_any_offset_in_heap(heap, sub).unwrap();
                        assert_eq!(view.as_slice(), expected);
                        assert_eq!(read_whole_byte_len_in_heap(heap, sub), Some(byte_len));
                        sub
                    })
                    .unwrap();
                owner
                    .with_turn_read(shifted, |read, word| {
                        assert!(read_binary(read, word).is_none());
                        assert!(read_binary_range(read, word, 0, 1).is_none());
                        let view = read_binary_any_offset(read, word).unwrap();
                        assert_eq!(view.as_slice(), expected);
                        assert_eq!(matches!(view, BinView::Inline { .. }), inline);
                    })
                    .unwrap();
            }
        }
    }

    #[test]
    fn shifted_window_ending_at_the_exact_root_end_is_inline_at_64_bytes() {
        let root: Vec<u8> = (100..165u8).collect();
        let words = sub_bin_over_heap_bin(&root, (0, 3), 0, ON_HEAP_BIN_LIMIT);
        read_crafted(&words, |len, view| {
            let view = view.unwrap();
            assert_eq!(len, Some(ON_HEAP_BIN_LIMIT));
            assert!(matches!(view, BinView::Inline { len: 64, .. }));
            assert_eq!(view.as_slice(), realigned(&root, 3));
        });
        // One more byte would end three bits past the root.
        for byte_len in [65, usize::MAX] {
            let words = sub_bin_over_heap_bin(&root, (0, 3), 0, byte_len);
            read_crafted(&words, |len, view| {
                assert_eq!(len, None);
                assert!(view.is_none());
            });
        }
    }

    #[test]
    fn range_reader_rejects_every_range_of_a_window_its_root_does_not_cover() {
        // Ten bytes at bit offset 3 end three bits past a ten-byte root.
        for (byte_len, valid) in [(9, true), (10, false)] {
            let young = sub_bin_over_heap_bin(&[7; 10], (0, 3), 0, byte_len);
            let bins = OffHeapBinTable::default();
            let word = RawWord::direct(TAG_BOXED, SPACE_YOUNG, 0);
            let read = TurnRead::new([&young, &[], &[], &[]], &bins);
            for (from, len) in [(0, 0), (0, 1), (8, 1)] {
                let view = read_binary_range_any_offset(&read, read.brand(word), from, len);
                assert_eq!(view.is_some(), valid, "{byte_len}: {from}+{len}");
            }

            let mut owner = RegionOwner::with_capacity(64, 64);
            owner
                .with_heap_mut(|heap| {
                    heap.young[..young.len()].copy_from_slice(&young);
                    heap.young_top = young.len();
                    for (from, len) in [(0, 0), (0, 1), (8, 1)] {
                        let view = read_binary_range_any_offset_in_heap(heap, word, from, len);
                        assert_eq!(view.is_some(), valid, "{byte_len}: {from}+{len}");
                    }
                })
                .unwrap();
        }
    }

    #[test]
    fn in_heap_readers_follow_a_shifted_descriptor_that_spilled_to_overflow() {
        let root = [0x5A; 40];
        let expected = realigned(&root, 3);
        let mut owner = RegionOwner::with_capacity(64, 64);
        owner
            .with_heap_mut(|heap| {
                let parent = alloc_binary_raw(heap, &root);
                heap.young_top = heap.young.len();
                let sub = sub_bitstring_slice_raw(heap, parent, 3, expected.len() * 8).unwrap();
                assert_eq!(parent.tag(), TAG_BOXED);
                assert!(sub.as_overflow_ref().is_some());
                assert_eq!(read_whole_byte_len_in_heap(heap, sub), Some(expected.len()));
                let range = read_binary_range_any_offset_in_heap(heap, sub, 30, 9).unwrap();
                assert_eq!(range.as_slice(), &expected[30..]);
                assert!(read_binary_range_any_offset_in_heap(heap, sub, 30, 10).is_none());
            })
            .unwrap();
    }

    #[test]
    fn shifted_empty_window_is_validated_against_its_root() {
        for (byte_off, valid) in [(0, true), (9, true), (10, false), (usize::MAX, false)] {
            let words = sub_bin_over_heap_bin(&[7; 10], (0, 3), byte_off, 0);
            read_crafted(&words, |len, view| {
                assert_eq!(len, valid.then_some(0), "byte_off {byte_off}");
                assert_eq!(view.is_some(), valid, "byte_off {byte_off}");
                assert!(view.is_none_or(|v| matches!(v, BinView::Borrowed([]))));
            });
        }
    }

    #[test]
    fn whole_byte_readers_reject_trailing_bits_and_match_contexts() {
        // `<<1:3>>` and trailing bits after whole bytes, at aligned and shifted offsets.
        for (bit_off_rem, byte_len) in [(0, 0), (5, 0), (0, 2), (5, 2)] {
            let words = sub_bin_over_heap_bin(&[7; 10], (3, bit_off_rem), 0, byte_len);
            read_crafted(&words, |len, view| {
                assert_eq!(len, None);
                assert!(view.is_none());
            });
        }

        let mut owner = RegionOwner::with_capacity(64, 64);
        let (ctx, _) = owner
            .with_heap_mut(|heap| {
                let bin = alloc_binary_raw(heap, b"hello");
                let ctx = crate::bs_match::bs_start_match_raw(heap, bin).unwrap();
                assert!(read_whole_byte_len_in_heap(heap, ctx).is_none());
                assert!(read_binary_any_offset_in_heap(heap, ctx).is_none());
                ctx
            })
            .unwrap();
        owner
            .with_turn_read(ctx, |read, word| {
                assert!(read_whole_byte_len(read, word).is_none());
                assert!(read_binary_any_offset(read, word).is_none());
                assert!(read_binary_range_any_offset(read, word, 0, 0).is_none());
                assert!(matches!(
                    read_binary_any_offset_capped(read, word, 0),
                    Ok(None)
                ));
            })
            .unwrap();
    }

    #[test]
    fn range_and_capped_readers_bound_what_a_shifted_binary_realigns() {
        let payload: Vec<u8> = (0..=255u8).cycle().take(10_000).collect();
        let expected = realigned(&payload, 3);
        let mut owner = RegionOwner::with_capacity(256, 256);
        let (shifted, _) = owner
            .with_heap_mut(|heap| {
                let refc = alloc_binary_raw(heap, &payload);
                sub_bitstring_slice_raw(heap, refc, 3, expected.len() * 8).unwrap()
            })
            .unwrap();
        owner
            .with_turn_read(shifted, |read, word| {
                let range = |from, len| read_binary_range_any_offset(read, word, from, len);
                let small = range(9_935, 64).unwrap();
                assert!(matches!(small, BinView::Inline { .. }));
                assert_eq!(small.as_slice(), &expected[9_935..]);
                let BinView::Owned(block) = range(1_000, 4_096).unwrap() else {
                    panic!("a realigned block above 64 bytes is owned");
                };
                assert_eq!(block, &expected[1_000..5_096]);
                assert!(range(9_999, 0).is_some());
                assert!(range(9_999, 1).is_none());
                assert!(range(10_000, 0).is_none());
                assert!(range(1, usize::MAX).is_none());

                let capped = |max| read_binary_any_offset_capped(read, word, max);
                assert!(matches!(capped(9_998), Err(HeapErr::SystemLimit)));
                assert_eq!(capped(9_999).unwrap().unwrap().as_slice(), expected);
            })
            .unwrap();
    }

    #[test]
    fn referenced_byte_size_rejects_missing_refc_backing() {
        let mut owner = RegionOwner::with_capacity(64, 64);
        let (dangling_refc, _) = owner
            .with_heap_mut(|heap| alloc_refc_header(heap, 80, 99))
            .unwrap();
        let (res, _) = owner
            .with_heap_mut(|heap| bitstring_referenced_byte_size_raw(heap, dangling_refc))
            .unwrap();
        assert_eq!(res, Err(HeapErr::BadArg));
    }
}
