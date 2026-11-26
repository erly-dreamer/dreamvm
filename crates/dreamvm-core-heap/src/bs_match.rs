//! Zero-`ColdSlot` bit-syntax packet matcher (`HDR_MATCH_CTX`: 4 heap words on `Young`,
//! `[HDR_MATCH_CTX, backing_bin_word, bit_offset, bit_limit]`) for TLS 1.3 / WebSocket
//! header and frame parsing across Minor GCs.

use core::hint::cold_path;

use dreamvm_core_word::{
    HDR_HEAP_BIN, HDR_MATCH_CTX, HDR_REFC_BIN, HDR_SUB_BIN, HDR_SUBTAG_MASK, RawWord, SPACE_OLD,
    SPACE_YOUNG, TAG_BOXED, TAG_MASK, TAG_OVERFLOW,
};

use crate::binary::{
    ON_HEAP_BIN_LIMIT, alloc_binary_raw, alloc_sub_bin_raw, check_offheap_binary_quota,
    extract_bytes_from_root_tail,
};
use crate::region::{HeapErr, HeapMut};

/// Allocates a 4-word inline `HDR_MATCH_CTX` (`[HDR_MATCH_CTX, backing_bin, bit_offset, bit_limit]`)
/// on `Young` (or `OverflowScratch` if full) with **zero `ColdRecord` / `ColdSlot` allocations**.
pub fn bs_start_match_raw(heap: &mut HeapMut<'_>, bin: RawWord) -> Result<RawWord, HeapErr> {
    let Some((backing_bin, bit_offset, bit_limit)) = unwrap_matchable_binary(heap, bin) else {
        return Err(HeapErr::BadArg);
    };
    let top = heap.young_top;
    if (backing_bin.0 & TAG_MASK) != TAG_OVERFLOW
        && let Some(dst) = heap.young.get_mut(top..).and_then(|s| s.get_mut(..4))
    {
        dst[0] = RawWord::match_ctx_header();
        dst[1] = backing_bin;
        dst[2] = RawWord(bit_offset);
        dst[3] = RawWord(bit_limit);
        heap.young_top = top + 4;
        return Ok(RawWord::direct(TAG_BOXED, SPACE_YOUNG, top));
    }
    Ok(heap
        .overflow_mut()
        .alloc_match_ctx(backing_bin, bit_offset, bit_limit))
}

/// Reads an unsigned 8-bit integer (`<<X:8, ...>>`) and advances `bit_offset += 8` in place.
#[inline(always)]
pub fn bs_get_u8_raw(heap: &mut HeapMut<'_>, mctx: RawWord) -> Result<RawWord, HeapErr> {
    if let Some((orig, bit_off, bit_lim, mc_loc)) = read_match_ctx_header(heap, mctx)
        && (bit_off & 7) == 0
        && bit_lim.saturating_sub(bit_off) >= 8
    {
        let byte_pos = (bit_off >> 3) as usize;
        if let Some(byte) = read_aligned_u8_fast(heap, orig, byte_pos) {
            write_match_ctx_offset(heap, mc_loc, bit_off + 8);
            return Ok(RawWord::small(byte as i64));
        }
    }
    bs_get_bits_slow(heap, mctx, 8)
}

/// Reads a big-endian unsigned 16-bit integer (`<<Len:16/big, ...>>`) and advances `bit_offset += 16`.
#[inline(always)]
pub fn bs_get_u16_be_raw(heap: &mut HeapMut<'_>, mctx: RawWord) -> Result<RawWord, HeapErr> {
    if let Some((orig, bit_off, bit_lim, mc_loc)) = read_match_ctx_header(heap, mctx)
        && (bit_off & 7) == 0
        && bit_lim.saturating_sub(bit_off) >= 16
    {
        let byte_pos = (bit_off >> 3) as usize;
        if let Some(val) = read_aligned_u16_be_fast(heap, orig, byte_pos) {
            write_match_ctx_offset(heap, mc_loc, bit_off + 16);
            return Ok(RawWord::small(val as i64));
        }
    }
    bs_get_bits_slow(heap, mctx, 16)
}

/// Reads a big-endian unsigned 32-bit integer (`<<Seq:32/big, ...>>`).
///
/// Fast path: a byte-aligned, young-resident match context over a readable
/// `RefcBin` backing with at least 32 bits left. It reads the four bytes with
/// `u32::from_be_bytes` on the borrowed backing slice and advances the
/// context's cursor in place, without re-reading the context header. Anything
/// else takes the general `bs_get_bits_slow` route (widths through 60 bits,
/// any backing).
#[inline(always)]
pub fn bs_get_u32_be_raw(heap: &mut HeapMut<'_>, mctx: RawWord) -> Result<RawWord, HeapErr> {
    let w = mctx.0;
    if (w & 0b1_1111) == (((SPACE_YOUNG as u64) << 3) | TAG_BOXED) {
        let mc_idx = (w >> 5) as usize;
        if let Some(&[hdr, orig, bit_off_w, bit_lim_w]) = heap
            .young
            .get(..heap.young_top)
            .and_then(|y| y.get(mc_idx..))
            .and_then(|y| y.first_chunk::<4>())
        {
            let bit_off = bit_off_w.0;
            let bit_lim = bit_lim_w.0;
            if hdr.0 == HDR_MATCH_CTX
                && (bit_off & 7) == 0
                && bit_lim >= bit_off
                && (bit_lim - bit_off) >= 32
            {
                let byte_pos = (bit_off >> 3) as usize;
                if let Some(val) = read_refc_u32_be_fast(heap, orig, byte_pos) {
                    if let Some(slot) = heap.young.get_mut(mc_idx + 2) {
                        *slot = RawWord(bit_off + 32);
                    }
                    return Ok(RawWord::small(val as i64));
                }
            }
        }
    }
    bs_get_bits_slow(heap, mctx, 32)
}

#[inline(always)]
fn read_refc_u32_be_fast(heap: &HeapMut<'_>, orig: RawWord, byte_pos: usize) -> Option<u32> {
    if (orig.0 & TAG_MASK) != TAG_BOXED {
        return None;
    }
    let slice = heap.space_slice(orig.0)?;
    let pair = slice.get((orig.0 >> 5) as usize..)?.first_chunk::<2>()?;
    if (pair[0].0 & HDR_SUBTAG_MASK) != HDR_REFC_BIN {
        return None;
    }
    let total_len = RawWord::header_payload(pair[0].0);
    let bin_id = pair[1].0 as u32;
    let bytes = heap.bins.get_slice(bin_id, total_len)?;
    let chunk = bytes.get(byte_pos..)?.first_chunk::<4>()?;
    Some(u32::from_be_bytes(*chunk))
}

#[inline(always)]
fn read_aligned_u8_fast(heap: &HeapMut<'_>, orig: RawWord, byte_pos: usize) -> Option<u8> {
    let tail = heap.object_tail(orig, TAG_BOXED)?;
    let hdr = tail.first()?.0;
    match hdr & HDR_SUBTAG_MASK {
        HDR_REFC_BIN => {
            let total_len = RawWord::header_payload(hdr);
            let bin_id = tail.get(1)?.0 as u32;
            heap.bins
                .get_slice(bin_id, total_len)?
                .get(byte_pos)
                .copied()
        }
        HDR_HEAP_BIN => {
            let total_len = RawWord::header_payload(hdr);
            if byte_pos >= total_len {
                return None;
            }
            let word = tail.get(1 + (byte_pos >> 3))?.0;
            Some(((word >> ((byte_pos & 7) * 8)) & 0xFF) as u8)
        }
        _ => None,
    }
}

#[inline(always)]
fn read_aligned_u16_be_fast(heap: &HeapMut<'_>, orig: RawWord, byte_pos: usize) -> Option<u16> {
    let tail = heap.object_tail(orig, TAG_BOXED)?;
    let hdr = tail.first()?.0;
    match hdr & HDR_SUBTAG_MASK {
        HDR_REFC_BIN => {
            let total_len = RawWord::header_payload(hdr);
            let bin_id = tail.get(1)?.0 as u32;
            let bytes = heap.bins.get_slice(bin_id, total_len)?;
            let chunk = bytes.get(byte_pos..)?.first_chunk::<2>()?;
            Some(u16::from_be_bytes(*chunk))
        }
        HDR_HEAP_BIN => {
            let total_len = RawWord::header_payload(hdr);
            if byte_pos.checked_add(2)? > total_len {
                return None;
            }
            if (byte_pos & 7) <= 6 {
                let word = tail.get(1 + (byte_pos >> 3))?.0;
                let le16 = ((word >> ((byte_pos & 7) * 8)) & 0xFFFF) as u16;
                Some(le16.swap_bytes())
            } else {
                None
            }
        }
        _ => None,
    }
}

/// Extracts `byte_len` bytes (`<<Payload:Len/binary, ...>>`) from `mctx` and
/// advances `bit_offset += byte_len * 8` in place. A byte-aligned extraction
/// allocates a zero-copy `SubBin` over the backing root. A bit-shifted
/// extraction copies the bytes into an owned binary — an inline `HeapBin`
/// while they fit [`ON_HEAP_BIN_LIMIT`], a shared off-heap `RefcBin` above it
/// — failing with `BadArg` when the root window cannot supply them and with
/// `SystemLimit` when the off-heap binary quota refuses the above-inline copy,
/// leaving `bit_offset` unchanged on either error.
pub fn bs_get_binary_bytes_raw(
    heap: &mut HeapMut<'_>,
    mctx: RawWord,
    byte_len: usize,
) -> Result<RawWord, HeapErr> {
    let Some((orig, bit_off, bit_lim, mc_loc)) = read_match_ctx_header(heap, mctx) else {
        return Err(HeapErr::BadArg);
    };
    let Some(bits_needed) = (byte_len as u64).checked_mul(8) else {
        return Err(HeapErr::BadArg);
    };
    if bit_lim.saturating_sub(bit_off) < bits_needed {
        return Err(HeapErr::BadArg);
    }

    if (bit_off & 7) == 0 {
        let byte_off = (bit_off >> 3) as usize;
        let sub_val = alloc_sub_bin_raw(heap, 0, 0, orig, byte_off, byte_len)?;
        write_match_ctx_offset(heap, mc_loc, bit_off + bits_needed);
        return Ok(sub_val);
    }

    // The shifted copy leaves the heap above the inline limit; like every
    // off-heap binary allocation, it answers to the isolate's binary quota.
    if byte_len > ON_HEAP_BIN_LIMIT {
        check_offheap_binary_quota(byte_len)?;
    }

    // Resolve the root window once, shifting an already-owned unpacked literal
    // span in place and copying borrowed/inline spans directly from adjacent bytes.
    let out = if byte_len == 0 {
        Vec::new()
    } else {
        let shift = (bit_off as usize) & 7;
        let rshift = 8 - shift;
        let first_byte = (bit_off as usize) >> 3;
        let end_byte = (bit_off as usize + bits_needed as usize).div_ceil(8);
        let view = heap
            .object_tail(orig, TAG_BOXED)
            .and_then(|tail| {
                extract_bytes_from_root_tail(tail, heap.bins, first_byte, end_byte - first_byte)
            })
            .ok_or(HeapErr::BadArg)?;
        if view.as_slice().len() <= byte_len {
            return Err(HeapErr::BadArg);
        }
        match view {
            crate::binary::BinView::Owned(mut buf) => {
                for i in 0..byte_len {
                    buf[i] = (buf[i] << shift) | (buf[i + 1] >> rshift);
                }
                buf.truncate(byte_len);
                buf
            }
            other => {
                let src = other.as_slice();
                let mut buf = Vec::with_capacity(byte_len);
                for i in 0..byte_len {
                    buf.push((src[i] << shift) | (src[i + 1] >> rshift));
                }
                buf
            }
        }
    };
    let res = alloc_binary_raw(heap, &out);
    write_match_ctx_offset(heap, mc_loc, bit_off + bits_needed);
    Ok(res)
}

/// Tests whether `mctx` has exactly `expected_rem_bits` remaining (`bs_test_tail2` / `<<>>`).
#[inline(always)]
pub fn bs_test_tail_raw(heap: &HeapMut<'_>, mctx: RawWord, expected_rem_bits: u64) -> Option<bool> {
    let (_orig, bit_off, bit_lim, _loc) = read_match_ctx_header(heap, mctx)?;
    Some(bit_lim.saturating_sub(bit_off) == expected_rem_bits)
}

#[derive(Clone, Copy)]
enum MatchLoc {
    Young(usize),
    Old(usize),
    Overflow(usize),
}

#[inline(always)]
fn read_match_ctx_header(
    heap: &HeapMut<'_>,
    raw: RawWord,
) -> Option<(RawWord, u64, u64, MatchLoc)> {
    let tag = raw.0 & TAG_MASK;
    if tag == TAG_BOXED {
        let idx = (raw.0 >> 5) as usize;
        match ((raw.0 >> 3) as usize) & 0b11 {
            SPACE_YOUNG => {
                let mc = heap
                    .young
                    .get(..heap.young_top)?
                    .get(idx..)?
                    .first_chunk::<4>()?;
                if mc[0].0 != HDR_MATCH_CTX {
                    return None;
                }
                Some((mc[1], mc[2].0, mc[3].0, MatchLoc::Young(idx)))
            }
            SPACE_OLD => {
                let mc = heap.old.get(idx..)?.first_chunk::<4>()?;
                if mc[0].0 != HDR_MATCH_CTX {
                    return None;
                }
                let bit_off = heap.read_old_word(idx + 2).unwrap_or(mc[2]).0;
                Some((mc[1], bit_off, mc[3].0, MatchLoc::Old(idx)))
            }
            _ => None,
        }
    } else if tag == TAG_OVERFLOW {
        let (orig_tag, idx) = raw.as_overflow_ref()?;
        if orig_tag != TAG_BOXED {
            return None;
        }
        let mc = heap
            .overflow
            .as_ref()?
            .words
            .get(idx..)?
            .first_chunk::<4>()?;
        if mc[0].0 != HDR_MATCH_CTX {
            return None;
        }
        Some((mc[1], mc[2].0, mc[3].0, MatchLoc::Overflow(idx)))
    } else {
        None
    }
}

#[inline(always)]
fn write_match_ctx_offset(heap: &mut HeapMut<'_>, loc: MatchLoc, new_bit_off: u64) {
    match loc {
        MatchLoc::Young(idx) => {
            if let Some(slot) = heap.young.get_mut(idx + 2) {
                *slot = RawWord(new_bit_off);
            }
        }
        MatchLoc::Old(idx) => {
            heap.write_old_word(idx + 2, RawWord(new_bit_off));
        }
        MatchLoc::Overflow(idx) => {
            if let Some(ov) = heap.overflow.as_mut()
                && let Some(slot) = ov.words.get_mut(idx + 2)
            {
                *slot = RawWord(new_bit_off);
            }
        }
    }
}

#[inline(never)]
#[cold]
fn bs_get_bits_slow(
    heap: &mut HeapMut<'_>,
    mctx: RawWord,
    bit_width: usize,
) -> Result<RawWord, HeapErr> {
    cold_path();
    if bit_width == 0 || bit_width > 60 {
        return Err(HeapErr::BadArg);
    }
    let Some((orig, bit_off, bit_lim, mc_loc)) = read_match_ctx_header(heap, mctx) else {
        return Err(HeapErr::BadArg);
    };
    if bit_lim.saturating_sub(bit_off) < (bit_width as u64) {
        return Err(HeapErr::BadArg);
    }
    let Some(val) = read_bits_from_root(heap, orig, bit_off as usize, bit_width) else {
        return Err(HeapErr::BadArg);
    };
    write_match_ctx_offset(heap, mc_loc, bit_off + (bit_width as u64));
    Ok(RawWord::small(val as i64))
}

fn unwrap_matchable_binary(heap: &HeapMut<'_>, raw: RawWord) -> Option<(RawWord, u64, u64)> {
    let tail = heap.object_tail(raw, TAG_BOXED)?;
    let hdr = tail.first()?.0;
    match hdr & HDR_SUBTAG_MASK {
        HDR_HEAP_BIN | HDR_REFC_BIN => {
            let bytes = RawWord::header_payload(hdr) as u64;
            Some((raw, 0, bytes * 8))
        }
        HDR_SUB_BIN => {
            let sub = tail.first_chunk::<4>()?;
            let (bit_len_rem, bit_off_rem) = RawWord::sub_bin_rem_bits(hdr);
            let orig = sub[1];
            let bit_off = sub[2].0 * 8 + (bit_off_rem as u64);
            let bit_len = sub[3].0 * 8 + (bit_len_rem as u64);
            Some((orig, bit_off, bit_off + bit_len))
        }
        HDR_MATCH_CTX => {
            let mc = tail.first_chunk::<4>()?;
            let bit_off = if (raw.0 & TAG_MASK) == TAG_BOXED && raw.ptr_space() == SPACE_OLD {
                heap.read_old_word(raw.ptr_index() + 2).unwrap_or(mc[2]).0
            } else {
                mc[2].0
            };
            Some((mc[1], bit_off, mc[3].0))
        }
        _ => None,
    }
}

fn read_bits_from_root(
    heap: &HeapMut<'_>,
    orig: RawWord,
    bit_pos: usize,
    bit_count: usize,
) -> Option<u64> {
    let tail = heap.object_tail(orig, TAG_BOXED)?;
    let hdr = tail.first()?.0;
    let mut acc = 0u64;
    match hdr & HDR_SUBTAG_MASK {
        HDR_REFC_BIN => {
            let total_len = RawWord::header_payload(hdr);
            let bin_id = tail.get(1)?.0 as u32;
            let slice = heap.bins.get_slice(bin_id, total_len)?;
            for i in 0..bit_count {
                let abs = bit_pos + i;
                let byte = *slice.get(abs >> 3)?;
                let bit = (byte >> (7 - (abs & 7))) & 1;
                acc = (acc << 1) | (bit as u64);
            }
            Some(acc)
        }
        HDR_HEAP_BIN => {
            let total_len = RawWord::header_payload(hdr);
            if bit_pos.checked_add(bit_count)? > total_len.saturating_mul(8) {
                return None;
            }
            let data_words = total_len.div_ceil(8);
            let words = tail.get(1..1 + data_words)?;
            for i in 0..bit_count {
                let abs = bit_pos + i;
                let byte_idx = abs >> 3;
                let w = words.get(byte_idx >> 3)?.0;
                let byte = ((w >> ((byte_idx & 7) * 8)) & 0xFF) as u8;
                let bit = (byte >> (7 - (abs & 7))) & 1;
                acc = (acc << 1) | (bit as u64);
            }
            Some(acc)
        }
        _ => None,
    }
}

/// Copies the whole-byte remainder of a matchable window to an owned `Vec<u8>`.
/// Accepts a byte-aligned root, `SubBin`, or match context (the same windows
/// `bs_start_match_raw` wraps); a bit-shifted window or an unreadable root is
/// `None`. The root supplies the requested byte range through `binary.rs`'s
/// packed byte-range helper `extract_bytes_from_root_tail`, borrowing it out
/// of a `RefcBin` and unpacking it out of a `HeapBin`.
pub fn extract_aligned_bytes_in_heap(heap: &HeapMut<'_>, raw: RawWord) -> Option<Vec<u8>> {
    let (orig, bit_off, bit_lim) = unwrap_matchable_binary(heap, raw)?;
    if (bit_off & 7) != 0 || ((bit_lim - bit_off) & 7) != 0 {
        return None;
    }
    let byte_off = (bit_off >> 3) as usize;
    let byte_len = ((bit_lim - bit_off) >> 3) as usize;
    let tail = heap.object_tail(orig, TAG_BOXED)?;
    let view = extract_bytes_from_root_tail(tail, heap.bins, byte_off, byte_len)?;
    Some(view.into_vec())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::binary::{
        ON_HEAP_BIN_LIMIT, binary_byte_size_raw, binary_part_signed_raw, read_binary,
        sub_bitstring_slice_raw, unwrap_bit_window_in_heap,
    };
    use crate::quota::{IsolateMemoryQuota, IsolateQuotaAccount, with_isolate_quota};
    use crate::region::RegionOwner;

    #[test]
    fn zero_coldslot_bs_match_parses_aligned_and_unaligned_frames_across_gc() {
        let mut owner = RegionOwner::with_capacity(64, 128);
        let mut wire = Vec::with_capacity(80);
        wire.push(0x16); // TLS Handshake Type
        wire.extend_from_slice(&0x0303u16.to_be_bytes());
        wire.extend_from_slice(&0xDEADBEEFu32.to_be_bytes());
        wire.extend_from_slice(&[0x42; 70]);

        let (mut mctx, ov0) = owner
            .with_heap_mut(|heap| {
                let bin = alloc_binary_raw(heap, &wire);
                let mc = bs_start_match_raw(heap, bin).unwrap();
                assert_eq!(bs_get_u8_raw(heap, mc).unwrap().as_small(), Some(0x16));
                assert_eq!(
                    bs_get_u16_be_raw(heap, mc).unwrap().as_small(),
                    Some(0x0303)
                );
                assert_eq!(
                    bs_get_u32_be_raw(heap, mc).unwrap().as_small(),
                    Some(0xDEADBEEFu32 as i64)
                );
                mc
            })
            .unwrap();

        // Force TWO Minor GCs so `mctx` promotes to `SPACE_OLD`, then finish parsing!
        owner.collect_minor(core::slice::from_mut(&mut mctx), ov0.as_ref());
        owner.collect_minor(core::slice::from_mut(&mut mctx), None);
        assert_eq!(mctx.ptr_space(), SPACE_OLD);

        let (payload_sub, _) = owner
            .with_heap_mut(|heap| {
                let sub = bs_get_binary_bytes_raw(heap, mctx, 70).unwrap();
                assert_eq!(bs_test_tail_raw(heap, mctx, 0), Some(true));
                sub
            })
            .unwrap();

        owner
            .with_turn_read(payload_sub, |read, bw| {
                assert_eq!(read_binary(read, bw).unwrap().as_slice(), &[0x42; 70]);
            })
            .unwrap();

        // Also test unaligned 3-bit-shifted bitstring matching!
        let (unaligned_val, _) = owner
            .with_heap_mut(|heap| {
                let b = alloc_binary_raw(heap, &[0b1011_1010, 0b0110_0000]);
                let shifted = sub_bitstring_slice_raw(heap, b, 3, 10).unwrap();
                let mc = bs_start_match_raw(heap, shifted).unwrap();
                let u8_v = bs_get_u8_raw(heap, mc).unwrap();
                assert_eq!(bs_test_tail_raw(heap, mc, 2), Some(true));
                u8_v
            })
            .unwrap();
        assert_eq!(unaligned_val.as_small(), Some(0b1101_0011));
    }

    #[test]
    fn window_and_byte_readers_share_one_queued_old_cursor() {
        let mut owner = RegionOwner::with_capacity(256, 512);
        let ((mut mctx, total_bits), ov0) = owner
            .with_heap_mut(|heap| {
                let bin = alloc_binary_raw(heap, &[0xA5; 16]);
                let mc = bs_start_match_raw(heap, bin).unwrap();
                (mc, 16 * 8)
            })
            .unwrap();

        // Promote the match context to `SPACE_OLD`, where cursor advances queue
        // as intra-scope old-word writes.
        owner.collect_minor(core::slice::from_mut(&mut mctx), ov0.as_ref());
        owner.collect_minor(core::slice::from_mut(&mut mctx), None);
        assert_eq!(mctx.ptr_space(), SPACE_OLD);

        // One heap scope: the match reader queues a cursor advance, a failing
        // match must leave it alone, and the generic window, byte-size, and
        // part readers must observe the same active value.
        let ((avail_bits, byte_size, past_window_refused, preserved_after_fail), _) = owner
            .with_heap_mut(|heap| {
                bs_get_u8_raw(heap, mctx).unwrap();
                let preserved_after_fail = bs_get_binary_bytes_raw(heap, mctx, 16).is_err();
                let (_, _, avail_bits) = unwrap_bit_window_in_heap(heap, mctx).unwrap();
                let byte_size = binary_byte_size_raw(heap, mctx).unwrap();
                // The last readable byte boundary: one more byte must refuse.
                let past_window_refused = binary_part_signed_raw(heap, mctx, 15, 1).is_err();
                (
                    avail_bits,
                    byte_size,
                    past_window_refused,
                    preserved_after_fail,
                )
            })
            .unwrap();
        assert!(preserved_after_fail);
        assert_eq!(avail_bits, total_bits - 8);
        assert_eq!(byte_size.as_small(), Some(((total_bits - 8) / 8) as i64));
        assert!(past_window_refused);
    }

    #[test]
    fn shifted_binary_extraction_copies_off_heap_across_the_inline_threshold() {
        let mut owner = RegionOwner::with_capacity(256, 512);
        let mut wire = vec![0u8; 80];
        wire[1..].fill(0xFF);
        let expected: Vec<u8> = (0..70usize)
            .map(|k| {
                (0..8usize)
                    .map(|i| {
                        let abs = 3 + 8 * k + i;
                        let bit = (wire[abs >> 3] >> (7 - (abs & 7))) & 1;
                        bit << (7 - i)
                    })
                    .sum()
            })
            .collect();

        let (sub, _) = owner
            .with_heap_mut(|heap| {
                let bin = alloc_binary_raw(heap, &wire);
                sub_bitstring_slice_raw(heap, bin, 3, 70 * 8).unwrap()
            })
            .unwrap();

        let ((payload, consumed), _) = owner
            .with_heap_mut(|heap| {
                let mc = bs_start_match_raw(heap, sub).unwrap();
                let payload = bs_get_binary_bytes_raw(heap, mc, 70).unwrap();
                let consumed = bs_test_tail_raw(heap, mc, 0);
                let off_heap = heap
                    .object_tail(payload, TAG_BOXED)
                    .and_then(|tail| tail.first())
                    .is_some_and(|hdr| (hdr.0 & HDR_SUBTAG_MASK) == HDR_REFC_BIN);
                assert!(
                    off_heap,
                    "a {ON_HEAP_BIN_LIMIT}-byte-plus copy leaves the heap"
                );
                (payload, consumed)
            })
            .unwrap();

        assert_eq!(consumed, Some(true));
        owner
            .with_turn_read(payload, |read, bw| {
                assert_eq!(read_binary(read, bw).unwrap().as_slice(), &expected);
            })
            .unwrap();
    }

    #[test]
    fn shifted_extraction_refuses_above_inline_copies_at_the_binary_quota() {
        let quota = IsolateQuotaAccount::new(IsolateMemoryQuota {
            max_binary_bytes: ON_HEAP_BIN_LIMIT,
            ..IsolateMemoryQuota::default()
        });
        let mut owner = RegionOwner::with_capacity(256, 512);
        let mut wire = vec![0u8; 80];
        wire[1..].fill(0xFF);

        let (sub, _) = owner
            .with_heap_mut(|heap| {
                let bin = alloc_binary_raw(heap, &wire);
                sub_bitstring_slice_raw(heap, bin, 3, 70 * 8).unwrap()
            })
            .unwrap();

        // A 70-byte shifted copy exceeds the 64-byte inline limit and the
        // quota; it must refuse without advancing the match cursor.
        let ((refusal, cursor_untouched), _) = with_isolate_quota(Some(&quota), || {
            owner
                .with_heap_mut(|heap| {
                    let mc = bs_start_match_raw(heap, sub).unwrap();
                    let refusal = bs_get_binary_bytes_raw(heap, mc, 70);
                    let cursor_untouched = bs_test_tail_raw(heap, mc, 70 * 8);
                    (refusal, cursor_untouched)
                })
                .unwrap()
        });
        assert_eq!(refusal, Err(HeapErr::SystemLimit));
        assert_eq!(cursor_untouched, Some(true));

        // The same extraction succeeds without a binding quota (the refusal
        // came from the quota, not the shape).
        let (payload, _) = owner
            .with_heap_mut(|heap| {
                let mc = bs_start_match_raw(heap, sub).unwrap();
                bs_get_binary_bytes_raw(heap, mc, 70).unwrap()
            })
            .unwrap();
        let mut expected = vec![0x07u8];
        expected.extend_from_slice(&[0xFF; 69]);
        owner
            .with_turn_read(payload, |read, bw| {
                assert_eq!(read_binary(read, bw).unwrap().as_slice(), &expected);
            })
            .unwrap();
    }
}
