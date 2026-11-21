//! `lists:reverse/1,2` over a long list, reversed across the caller's turns
//! as OTP's trapping `lists_reverse_2` does (`erl_bif_lists.c`): sixty cells
//! a reduction, as its on-heap path counts them, and a slice that leaves
//! cells over bills all its reductions.

use dreamvm_core_heap::cold_resources::ColdResourceTable;
use dreamvm_core_heap::{OriginAlloc, ProcWordVec};
use dreamvm_core_word::{AtomTable, RawWord, TAG_CONS};

use crate::compat_v1_shim::{CoreYieldStep, CoreYieldingBif, yield_core_bif};
use crate::{BifCtx, BifErr, BifRet, BifVal};

/// Cells reversed per reduction (`lists_reverse_onheap`).
const CELLS_PER_RED: u64 = 60;
/// Reductions a reversal may spend in the call itself.
const INLINE_REDUCTIONS: u64 = 64;

const LIST: usize = 0;
const ACC: usize = 1;

/// A reversal in progress: the cells still to take and the result so far.
pub struct Reverse;

/// Reverses up to `cells` cells of `roots[LIST]` onto `roots[ACC]`; `None`
/// for an improper list, otherwise the cells taken.
fn reverse_cells(ctx: &mut BifCtx<'_>, roots: &mut ProcWordVec, cells: u64) -> Option<u64> {
    let mut list = roots[LIST];
    let mut acc = roots[ACC];
    let mut taken = 0;
    while taken < cells && list.tag() == TAG_CONS {
        let &[head, tail] = ctx.heap.object_tail(list, TAG_CONS)?.get(..2)? else {
            return None;
        };
        acc = ctx.heap.alloc_cons(head, acc);
        list = tail;
        taken += 1;
    }
    if list.tag() != TAG_CONS && !list.is_nil() {
        return None;
    }
    roots[LIST] = list;
    roots[ACC] = acc;
    Some(taken)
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
        let cells = u64::from(reductions_budget) * CELLS_PER_RED;
        let Some(taken) = reverse_cells(ctx, roots, cells) else {
            return CoreYieldStep::Failed {
                err: BifErr::BadArg,
                culprit: RawWord::nil(),
                reductions: reductions_budget,
            };
        };
        if roots[LIST].is_nil() {
            CoreYieldStep::Complete {
                result: roots[ACC],
                reductions: u32::try_from(taken / CELLS_PER_RED).unwrap_or(u32::MAX),
            }
        } else {
            CoreYieldStep::BudgetExhausted {
                reductions: reductions_budget,
            }
        }
    }

    fn trap_mfa(&self) -> Option<crate::compat_v1_shim::TrapMfa> {
        Some(("lists", "reverse", 2))
    }
}

/// `lists:reverse(List, Tail)`: in the call for a short list, otherwise in
/// slices across the caller's turns.
pub fn reverse<'call>(ctx: &mut BifCtx<'call>, list: RawWord, tail: RawWord) -> BifRet<'call> {
    if list.is_nil() {
        return BifRet::ok(BifVal::from_raw_unchecked_call(tail));
    }
    if list.tag() != TAG_CONS {
        return BifRet::err(BifErr::BadArg);
    }
    let mut roots = ProcWordVec::with_capacity_in(2, OriginAlloc::new());
    roots.push(list);
    roots.push(tail);
    let Some(taken) = reverse_cells(ctx, &mut roots, INLINE_REDUCTIONS * CELLS_PER_RED) else {
        return BifRet::err(BifErr::BadArg);
    };
    if roots[LIST].is_nil() {
        crate::registry::charge_reductions(
            1 + u32::try_from(taken / CELLS_PER_RED).unwrap_or(u32::MAX),
        );
        return BifRet::ok(BifVal::from_raw_unchecked_call(roots[ACC]));
    }
    // The rest continues in slices from where the call stopped; the call's
    // own cells are billed with the first slice's.
    crate::registry::charge_reductions(
        1 + u32::try_from(taken / CELLS_PER_RED).unwrap_or(u32::MAX),
    );
    yield_core_bif(Box::new(Reverse), roots)
}

/// Bytes `binary_to_list` turns into list cells per reduction
/// (`ERTS_B2L_BYTES_PER_REDUCTION`).
const B2L_BYTES_PER_RED: usize = 256;

/// The reductions OTP bills for a chunk of `bytes` (`binary_to_list_chunk`).
fn b2l_reductions(bytes: usize) -> u32 {
    if bytes == 0 {
        return 0;
    }
    u32::try_from((bytes - 1) / B2L_BYTES_PER_RED + 1).unwrap_or(u32::MAX)
}

/// `binary_to_list` of a large binary: OTP's chunks of `(reds + 1) * 256`
/// bytes, built from the end. Its roots are the binary and the list so far.
pub struct BinaryToList {
    lo: usize,
    hi: usize,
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
        let bytes = {
            let r = dreamvm_core_heap::region::TurnRead::new(
                [
                    &ctx.heap.young[..ctx.heap.young_top],
                    &*ctx.heap.old,
                    ctx.heap.lit,
                    &[],
                ],
                ctx.heap.bins,
            );
            let Some(view) = dreamvm_core_heap::binary::read_binary(&r, r.brand(roots[LIST]))
            else {
                return CoreYieldStep::Failed {
                    err: BifErr::BadArg,
                    culprit: RawWord::nil(),
                    reductions: 1,
                };
            };
            let chunk = ((reductions_budget as usize) + 1)
                .saturating_mul(B2L_BYTES_PER_RED)
                .min(self.hi - self.lo);
            view.as_slice()[self.hi - chunk..self.hi].to_vec()
        };
        let mut acc = roots[ACC];
        for &b in bytes.iter().rev() {
            acc = ctx.heap.alloc_cons(RawWord::small(i64::from(b)), acc);
        }
        roots[ACC] = acc;
        self.hi -= bytes.len();
        let reductions = b2l_reductions(bytes.len());
        if self.hi == self.lo {
            CoreYieldStep::Complete {
                result: acc,
                reductions,
            }
        } else {
            CoreYieldStep::BudgetExhausted { reductions }
        }
    }

    fn trap_mfa(&self) -> Option<crate::compat_v1_shim::TrapMfa> {
        Some(("erts_internal", "binary_to_list_continue", 1))
    }
}

/// Whether `binary_to_list` of `len` bytes runs in the call (as OTP's
/// one-chunk path does when the reductions suffice), billing OTP's rate;
/// `None` when it should continue in slices.
pub fn binary_to_list_inline_reductions(len: usize) -> Option<u32> {
    (len <= INLINE_REDUCTIONS as usize * B2L_BYTES_PER_RED).then(|| b2l_reductions(len))
}

/// Continues `binary_to_list` of `bin`'s bytes `lo..hi` in slices.
pub fn binary_to_list_in_slices<'call>(bin: RawWord, lo: usize, hi: usize) -> BifRet<'call> {
    let mut roots = ProcWordVec::with_capacity_in(2, OriginAlloc::new());
    roots.push(bin);
    roots.push(RawWord::nil());
    yield_core_bif(Box::new(BinaryToList { lo, hi }), roots)
}
