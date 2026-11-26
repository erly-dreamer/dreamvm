//! Cooperative chunked `lists:reverse/1,2` and `erlang:binary_to_list/1,3`
//! over large inputs.
//!
//! Short inputs (`<= 16_384` cells or bytes) complete inline with zero
//! continuation allocation and charge `work >> K` reductions. Larger inputs
//! yield cooperatively across turns, reporting the real public BIF MFA.

use dreamvm_core_heap::cold_resources::ColdResourceTable;
use dreamvm_core_heap::region::HeapMut;
use dreamvm_core_heap::{OriginAlloc, ProcWordVec};
use dreamvm_core_word::{
    AtomTable, HDR_HEAP_BIN, HDR_REFC_BIN, HDR_SUB_BIN, HDR_SUBTAG_MASK, RawWord, SPACE_YOUNG,
    TAG_BOXED, TAG_CONS,
};

use dreamvm_core_bif::yielding::{CoreYieldStep, CoreYieldingBif, yield_core_bif};
use dreamvm_core_bif::{BifCtx, BifErr, BifRet, BifVal};

/// Cells reversed per reduction (`>> 6`).
const CELLS_PER_RED_SHIFT: u32 = 6;
const CELLS_PER_RED: u64 = 1 << CELLS_PER_RED_SHIFT;
/// Maximum cells reversed inline before yielding to a continuation.
const INLINE_LIST_CELLS: u64 = 16_384;

const LIST: usize = 0;
const ACC: usize = 1;

/// A `lists:reverse/1,2` continuation: remaining input at `roots[LIST]` and
/// accumulated output at `roots[ACC]`.
pub struct Reverse;

#[inline(always)]
fn is_cons_word(w: RawWord) -> bool {
    w.tag() == TAG_CONS || w.as_overflow_ref().is_some_and(|(t, _)| t == TAG_CONS)
}

/// Reverses up to `max_cells` cells from `list` onto `acc` in slice-batched
/// 256-cell chunks (`2 * N` words reserved once on `young` per chunk rather
/// than per-cell `alloc_cons` checks); returns `None` for an improper list,
/// otherwise `(remaining_list, new_acc, cells_taken)`.
#[inline]
fn reverse_cells_step(
    ctx: &mut BifCtx<'_>,
    mut list: RawWord,
    mut acc: RawWord,
    max_cells: u64,
) -> Option<(RawWord, RawWord, u64)> {
    const BATCH: usize = 256;
    let mut buf = [RawWord::nil(); BATCH];
    let mut taken = 0u64;
    while taken < max_cells && is_cons_word(list) {
        let limit = usize::try_from((max_cells - taken).min(BATCH as u64)).unwrap_or(BATCH);
        let mut n = 0usize;
        while n < limit && is_cons_word(list) {
            let &[head, tail] = ctx.heap.object_tail(list, TAG_CONS)?.get(..2)? else {
                return None;
            };
            buf[n] = head;
            list = tail;
            n += 1;
        }
        if !is_cons_word(list) && !list.is_nil() {
            return None;
        }
        if n > 0 {
            let any_overflow = (acc.0 & dreamvm_core_word::TAG_MASK)
                == dreamvm_core_word::TAG_OVERFLOW
                || buf[..n].iter().any(|w| {
                    (w.0 & dreamvm_core_word::TAG_MASK) == dreamvm_core_word::TAG_OVERFLOW
                });
            let need = n * 2;
            let top = ctx.heap.young_top;
            if !any_overflow
                && let Some(end) = top.checked_add(need)
                && let Some(dst) = ctx.heap.young.get_mut(top..end)
            {
                for (i, cell) in dst.as_chunks_mut::<2>().0.iter_mut().enumerate() {
                    cell[0] = buf[n - 1 - i];
                    cell[1] = if i + 1 < n {
                        RawWord::direct(TAG_CONS, SPACE_YOUNG, top + (i + 1) * 2)
                    } else {
                        acc
                    };
                }
                ctx.heap.young_top = end;
                acc = RawWord::direct(TAG_CONS, SPACE_YOUNG, top);
            } else {
                let ov = ctx.heap.overflow_mut();
                let start = ov.words.len();
                ov.words.reserve(need);
                for i in 0..n {
                    ov.words.push(buf[n - 1 - i]);
                    ov.words.push(if i + 1 < n {
                        RawWord::overflow_ref(TAG_CONS, start + (i + 1) * 2)
                    } else {
                        acc
                    });
                }
                acc = RawWord::overflow_ref(TAG_CONS, start);
            }
            taken += n as u64;
        }
    }
    if !is_cons_word(list) && !list.is_nil() {
        return None;
    }
    Some((list, acc, taken))
}

impl CoreYieldingBif for Reverse {
    fn step(
        &mut self,
        ctx: &mut BifCtx<'_>,
        _atoms: &AtomTable,
        _resources: &mut ColdResourceTable,
        roots: &mut ProcWordVec,
        reductions_budget: u32,
    ) -> CoreYieldStep {
        let cells = u64::from(reductions_budget.max(1)) << CELLS_PER_RED_SHIFT;
        let Some((list, acc, taken)) = reverse_cells_step(ctx, roots[LIST], roots[ACC], cells)
        else {
            return CoreYieldStep::Failed {
                err: BifErr::BadArg,
                culprit: RawWord::nil(),
                reductions: reductions_budget,
            };
        };
        roots[LIST] = list;
        roots[ACC] = acc;
        if list.is_nil() {
            CoreYieldStep::Complete {
                result: acc,
                reductions: u32::try_from(taken >> CELLS_PER_RED_SHIFT).unwrap_or(u32::MAX),
            }
        } else {
            CoreYieldStep::BudgetExhausted {
                reductions: reductions_budget,
            }
        }
    }
}

/// `lists:reverse(List, Tail)`: completes inline with zero continuation
/// allocation for lists up to `16_384` cells, otherwise yields in slices.
pub fn reverse<'call>(ctx: &mut BifCtx<'call>, list: RawWord, tail: RawWord) -> BifRet<'call> {
    if list.is_nil() {
        return BifRet::ok(BifVal::from_raw_unchecked_call(tail));
    }
    if !is_cons_word(list) {
        return BifRet::err(BifErr::BadArg);
    }
    let Some((rem, acc, taken)) = reverse_cells_step(ctx, list, tail, INLINE_LIST_CELLS) else {
        return BifRet::err(BifErr::BadArg);
    };
    let extra = u32::try_from(taken >> CELLS_PER_RED_SHIFT).unwrap_or(u32::MAX);
    if extra > 0 {
        ctx.charge_work(extra);
    }
    if rem.is_nil() {
        return BifRet::ok(BifVal::from_raw_unchecked_call(acc));
    }
    let mut roots = ProcWordVec::with_capacity_in(2, OriginAlloc::new());
    roots.push(rem);
    roots.push(acc);
    yield_core_bif(Box::new(Reverse), roots)
}

/// Bytes `binary_to_list` converts per reduction (`>> 8`).
const B2L_BYTES_PER_RED_SHIFT: u32 = 8;
const B2L_BYTES_PER_RED: usize = 1 << B2L_BYTES_PER_RED_SHIFT;
/// Maximum bytes converted inline before yielding to a continuation.
pub const INLINE_B2L_BYTES: usize = 16_384;

#[inline]
fn b2l_reductions(bytes: usize) -> u32 {
    u32::try_from(bytes >> B2L_BYTES_PER_RED_SHIFT).unwrap_or(u32::MAX)
}

/// `binary_to_list` continuation over a large binary, building from `hi` down
/// to `lo` in stack-buffered 4 KiB blocks without intermediate heap `Vec`s.
pub struct BinaryToList {
    lo: usize,
    hi: usize,
}

/// Copies `dst.len()` whole bytes starting at byte offset `start` from any
/// whole-byte binary (byte-aligned or bit-shifted sub-binary) into `dst`.
fn copy_whole_byte_range(heap: &HeapMut<'_>, bin: RawWord, start: usize, dst: &mut [u8]) -> bool {
    let end = match start.checked_add(dst.len()) {
        Some(e) => e,
        None => return false,
    };
    {
        let r = dreamvm_core_heap::region::TurnRead::new(
            [&heap.young[..heap.young_top], heap.old, heap.lit, &[]],
            heap.bins,
        );
        if let Some(view) = dreamvm_core_heap::binary::read_binary(&r, r.brand(bin)) {
            if let Some(slice) = view.as_slice().get(start..end) {
                dst.copy_from_slice(slice);
                return true;
            }
            return false;
        }
    }
    // Bit-shifted whole-byte sub-binary (`bit_len_rem == 0 && bit_off_rem != 0`).
    let Some(tail) = heap.object_tail(bin, TAG_BOXED) else {
        return false;
    };
    let Some(sub) = tail.first_chunk::<4>() else {
        return false;
    };
    let hdr = sub[0].0;
    if (hdr & HDR_SUBTAG_MASK) != HDR_SUB_BIN {
        return false;
    }
    let (bit_len_rem, bit_off_rem) = RawWord::sub_bin_rem_bits(hdr);
    if bit_len_rem != 0 || bit_off_rem == 0 {
        return false;
    }
    let orig = sub[1];
    let byte_off = sub[2].0 as usize;
    let byte_len = sub[3].0 as usize;
    if end > byte_len {
        return false;
    }
    let Some(bit_off) = byte_off
        .checked_add(start)
        .and_then(|b| b.checked_mul(8))
        .and_then(|bits| bits.checked_add(usize::from(bit_off_rem)))
    else {
        return false;
    };
    let shift = bit_off & 7;
    let start_byte = bit_off >> 3;
    let Some(orig_tail) = heap.object_tail(orig, TAG_BOXED) else {
        return false;
    };
    let Some(&orig_hdr_w) = orig_tail.first() else {
        return false;
    };
    let orig_hdr = orig_hdr_w.0;
    let orig_total = RawWord::header_payload(orig_hdr);
    let Some(need_end_byte) = start_byte.checked_add(dst.len() + 1) else {
        return false;
    };
    if need_end_byte > orig_total {
        return false;
    }
    match orig_hdr & HDR_SUBTAG_MASK {
        HDR_REFC_BIN => {
            let Some(&id_w) = orig_tail.get(1) else {
                return false;
            };
            let Some(slice) = heap.bins.get_slice(id_w.0 as u32, orig_total) else {
                return false;
            };
            let Some(win) = slice.get(start_byte..need_end_byte) else {
                return false;
            };
            for (out, pair) in dst.iter_mut().zip(win.array_windows::<2>()) {
                *out = (pair[0] << shift) | (pair[1] >> (8 - shift));
            }
            true
        }
        HDR_HEAP_BIN => {
            let Some(words) = orig_tail.get(1..1 + orig_total.div_ceil(8)) else {
                return false;
            };
            let read_byte = |idx: usize| -> u8 {
                let w = words.get(idx >> 3).map_or(0, |rw| rw.0);
                ((w >> ((idx & 7) * 8)) & 0xFF) as u8
            };
            for (i, out) in dst.iter_mut().enumerate() {
                let b0 = read_byte(start_byte + i);
                let b1 = read_byte(start_byte + i + 1);
                *out = (b0 << shift) | (b1 >> (8 - shift));
            }
            true
        }
        _ => false,
    }
}

impl CoreYieldingBif for BinaryToList {
    fn step(
        &mut self,
        ctx: &mut BifCtx<'_>,
        _atoms: &AtomTable,
        _resources: &mut ColdResourceTable,
        roots: &mut ProcWordVec,
        reductions_budget: u32,
    ) -> CoreYieldStep {
        let max_bytes = (reductions_budget.max(1) as usize)
            .saturating_mul(B2L_BYTES_PER_RED)
            .min(self.hi - self.lo);
        let mut remaining = max_bytes;
        let mut acc = roots[ACC];
        let mut buf = [0u8; 4096];

        while remaining > 0 {
            let block_len = remaining.min(buf.len());
            let block_start = self.hi - block_len;
            if !copy_whole_byte_range(&ctx.heap, roots[LIST], block_start, &mut buf[..block_len]) {
                return CoreYieldStep::Failed {
                    err: BifErr::BadArg,
                    culprit: RawWord::nil(),
                    reductions: 1,
                };
            }
            let block = &buf[..block_len];
            let need = block_len * 2;
            if let Some((_, young_free, top_ref)) = ctx.heap.split_young_for_write()
                && let Some(dst) = young_free.get_mut(..need)
            {
                let top = *top_ref;
                for (i, (cell, &b)) in dst
                    .as_chunks_mut::<2>()
                    .0
                    .iter_mut()
                    .zip(block.iter())
                    .enumerate()
                {
                    cell[0] = RawWord::small(i64::from(b));
                    cell[1] = if i + 1 < block_len {
                        RawWord::direct(TAG_CONS, SPACE_YOUNG, top + (i + 1) * 2)
                    } else {
                        acc
                    };
                }
                *top_ref = top + need;
                acc = RawWord::direct(TAG_CONS, SPACE_YOUNG, top);
            } else {
                for &b in block.iter().rev() {
                    acc = ctx.heap.alloc_cons(RawWord::small(i64::from(b)), acc);
                }
            }
            self.hi = block_start;
            remaining -= block_len;
        }
        roots[ACC] = acc;
        let reductions = b2l_reductions(max_bytes).max(1);
        if self.hi == self.lo {
            CoreYieldStep::Complete {
                result: acc,
                reductions,
            }
        } else {
            CoreYieldStep::BudgetExhausted {
                reductions: reductions_budget,
            }
        }
    }
}

/// Returns inline extra reductions for `binary_to_list` when `len <= 16_384`,
/// or `None` when the call should yield in slices.
#[must_use]
pub fn binary_to_list_inline_reductions(len: usize) -> Option<u32> {
    (len <= INLINE_B2L_BYTES).then(|| b2l_reductions(len))
}

/// Continues `binary_to_list` of `bin`'s bytes `lo..hi` in slices.
pub fn binary_to_list_in_slices<'call>(bin: RawWord, lo: usize, hi: usize) -> BifRet<'call> {
    let mut roots = ProcWordVec::with_capacity_in(2, OriginAlloc::new());
    roots.push(bin);
    roots.push(RawWord::nil());
    yield_core_bif(Box::new(BinaryToList { lo, hi }), roots)
}

const _: () = assert!(CELLS_PER_RED == 64);
