//! Cooperative chunked `lists:reverse/1,2`, `lists:subtract/2` and
//! `erlang:binary_to_list/1,3` over large inputs.
//!
//! Short inputs (`<= 16_384` cells or bytes) complete inline with zero
//! continuation allocation and charge `work >> K` reductions. Larger inputs
//! yield cooperatively across turns, reporting the real public BIF MFA.

use core::cmp::Ordering;

use dreamvm_core_heap::binary::{
    read_binary_range_any_offset_in_heap, read_whole_byte_len_in_heap,
};
use dreamvm_core_heap::cold_resources::ColdResourceTable;
use dreamvm_core_heap::compare::{BeamCmpCursor, beam_cmp_in_heap};
use dreamvm_core_heap::{OriginAlloc, ProcWordVec, Processes};
use dreamvm_core_word::{AtomTable, RawWord, SPACE_YOUNG, TAG_CONS, TAG_MASK, TAG_OVERFLOW};

use dreamvm_core_bif::yielding::{CoreYieldStep, CoreYieldingBif, yield_core_bif};
use dreamvm_core_bif::{BIF_RAW, BifCtx, BifErr, BifRet, BifVal};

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
/// than per-cell `alloc_cons` checks); returns `(remaining_list, new_acc, cells_taken)`, or
/// the cells it walked when `list` turns out to be improper.
#[inline]
fn reverse_cells_step(
    ctx: &mut BifCtx<'_>,
    mut list: RawWord,
    mut acc: RawWord,
    max_cells: u64,
) -> Result<(RawWord, RawWord, u64), u64> {
    const BATCH: usize = 256;
    let mut buf = [RawWord::nil(); BATCH];
    let mut taken = 0u64;
    while taken < max_cells && is_cons_word(list) {
        let limit = usize::try_from((max_cells - taken).min(BATCH as u64)).unwrap_or(BATCH);
        let mut n = 0usize;
        while n < limit && is_cons_word(list) {
            let Some(&[head, tail]) = ctx
                .heap
                .object_tail(list, TAG_CONS)
                .and_then(|cell| cell.get(..2))
            else {
                return Err(taken + n as u64);
            };
            buf[n] = head;
            list = tail;
            n += 1;
        }
        if !is_cons_word(list) && !list.is_nil() {
            return Err(taken + n as u64);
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
        return Err(taken);
    }
    Ok((list, acc, taken))
}

/// The reductions `cells` walked cells cost.
fn cells_to_reductions(cells: u64) -> u32 {
    u32::try_from(cells >> CELLS_PER_RED_SHIFT).unwrap_or(u32::MAX)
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
        let (list, acc, taken) = match reverse_cells_step(ctx, roots[LIST], roots[ACC], cells) {
            Ok(step) => step,
            Err(walked) => {
                return CoreYieldStep::Failed {
                    err: BifErr::BadArg,
                    culprit: RawWord::nil(),
                    reductions: cells_to_reductions(walked),
                };
            }
        };
        roots[LIST] = list;
        roots[ACC] = acc;
        if list.is_nil() {
            CoreYieldStep::Complete {
                result: acc,
                reductions: cells_to_reductions(taken),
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
        return BifRet::ok(BifVal::from_raw_unchecked_call(BIF_RAW, tail));
    }
    if !is_cons_word(list) {
        return BifRet::err(BifErr::BadArg);
    }
    let (rem, acc, taken) = match reverse_cells_step(ctx, list, tail, INLINE_LIST_CELLS) {
        Ok(step) => step,
        Err(walked) => {
            ctx.charge_work(cells_to_reductions(walked));
            return BifRet::err(BifErr::BadArg);
        }
    };
    ctx.charge_work(cells_to_reductions(taken));
    if rem.is_nil() {
        return BifRet::ok(BifVal::from_raw_unchecked_call(BIF_RAW, acc));
    }
    let mut roots = ProcWordVec::with_capacity_in(2, OriginAlloc::new());
    roots.push(rem);
    roots.push(acc);
    yield_core_bif(Box::new(Reverse), roots)
}

/// Elements read, moved or compared per reduction (`>> 5`).
const SUBTRACT_ITEMS_PER_RED_SHIFT: u32 = 5;
/// Binary bytes compared per reduction (`>> 8`).
const SUBTRACT_BYTES_PER_RED_SHIFT: u32 = 8;

const SUB_LHS: usize = 0;
const SUB_RHS: usize = 1;
const SUB_RESULT: usize = 2;

/// Work one slice of [`Subtract`] may do: the elements it reads, moves and
/// compares, and the binary bytes those comparisons look at.
struct Budget {
    fuel: usize,
    byte_fuel: usize,
    start_fuel: usize,
    start_byte_fuel: usize,
}

impl Budget {
    fn new(fuel: usize, byte_fuel: usize) -> Self {
        Self {
            fuel,
            byte_fuel,
            start_fuel: fuel,
            start_byte_fuel: byte_fuel,
        }
    }

    fn for_reductions(reductions: u32) -> Self {
        let reductions = reductions.max(1) as usize;
        Self::new(
            reductions << SUBTRACT_ITEMS_PER_RED_SHIFT,
            reductions << SUBTRACT_BYTES_PER_RED_SHIFT,
        )
    }

    /// What a call that completes inline may do.
    fn inline() -> Self {
        let items = INLINE_LIST_CELLS as usize;
        Self::new(
            items,
            items << (SUBTRACT_BYTES_PER_RED_SHIFT - SUBTRACT_ITEMS_PER_RED_SHIFT),
        )
    }

    fn is_spent(&self) -> bool {
        self.fuel == 0 || self.byte_fuel == 0
    }

    /// Reductions the work done so far costs.
    fn reductions(&self) -> u32 {
        let items = (self.start_fuel - self.fuel) >> SUBTRACT_ITEMS_PER_RED_SHIFT;
        let bytes = (self.start_byte_fuel - self.byte_fuel) >> SUBTRACT_BYTES_PER_RED_SHIFT;
        u32::try_from(items.saturating_add(bytes)).unwrap_or(u32::MAX)
    }
}

/// A distinct right-hand element and the occurrences of it still to remove.
#[derive(Clone, Copy)]
struct Entry {
    term: RawWord,
    count: usize,
}

/// Working storage of a parked call, owned by the process.
type Entries = Vec<Entry, OriginAlloc<Processes>>;

/// Makes room for `more` elements, or reports that the process may not have it.
fn reserve<T>(vec: &mut Vec<T, OriginAlloc<Processes>>, more: usize) -> Result<(), BifErr> {
    vec.try_reserve(more).map_err(|_| BifErr::SystemLimit)
}

#[derive(Clone, Copy)]
enum SubtractPhase {
    /// One operand is `[]`: checking that the other, `roots[at]`, is a proper list.
    Shape { at: usize },
    /// Collecting the right-hand elements.
    Collect,
    /// Merge sorting them in term order.
    Sort,
    /// Folding equal neighbours into one entry that counts them.
    Dedup,
    /// Dropping the left-hand elements the entries still owe, keeping the others.
    Drop,
    /// Linking the kept elements into the result, last first.
    Build,
}

/// A binary search for `head` among the entries, between `lo` and `hi`.
#[derive(Clone, Copy)]
struct Search {
    head: RawWord,
    lo: usize,
    hi: usize,
}

/// A `lists:subtract/2` continuation. `roots` hold the unread left and right
/// lists and the result built so far; the terms it keeps itself are traced
/// through [`CoreYieldingBif::visit_roots`].
///
/// Like OTP's, it orders the right-hand elements by `=:=` and looks up each
/// left-hand element among them. Every comparison runs on a [`BeamCmpCursor`]
/// under the slice's `Budget`, so an element of any size, or a long run of
/// equal ones, cannot hold a scheduler beyond it.
pub struct Subtract {
    phase: SubtractPhase,
    /// The right-hand elements: as read, then sorted, then one entry per distinct value.
    entries: Entries,
    /// The merge pass's output while sorting.
    merged: Entries,
    /// Merge pass: the run length, where this pair of runs starts, and whether
    /// that pair is open. `at` and `to` are the next entry of each run.
    width: usize,
    pair: usize,
    open: bool,
    at: usize,
    to: usize,
    search: Option<Search>,
    /// The comparison under way, if `comparing`.
    cmp: BeamCmpCursor,
    comparing: bool,
    /// The left-hand elements that stay, in order.
    kept: ProcWordVec,
}

impl Subtract {
    /// Starts `lhs -- rhs`, which are lists or `[]`, and the `roots` it keeps.
    /// An empty operand is settled by looking at the other list's spine alone.
    fn new(lhs: RawWord, rhs: RawWord) -> (Self, [RawWord; 3]) {
        let (phase, result) = if lhs.is_nil() {
            (SubtractPhase::Shape { at: SUB_RHS }, RawWord::nil())
        } else if rhs.is_nil() {
            (SubtractPhase::Shape { at: SUB_LHS }, lhs)
        } else {
            (SubtractPhase::Collect, RawWord::nil())
        };
        let work = Self {
            phase,
            entries: Vec::new_in(OriginAlloc::new()),
            merged: Vec::new_in(OriginAlloc::new()),
            width: 1,
            pair: 0,
            open: false,
            at: 0,
            to: 0,
            search: None,
            cmp: BeamCmpCursor::default(),
            comparing: false,
            kept: Vec::new_in(OriginAlloc::new()),
        };
        (work, [lhs, rhs, result])
    }

    /// Compares `a` with `b` in `=:=` order, or `None` when the budget runs out
    /// first. The same call, with the same terms, resumes it.
    fn compare(
        &mut self,
        ctx: &BifCtx<'_>,
        atoms: &AtomTable,
        (a, b): (RawWord, RawWord),
        budget: &mut Budget,
    ) -> Option<Ordering> {
        let is_object = |w: RawWord| w.is_direct_ptr() || (w.0 & TAG_MASK) == TAG_OVERFLOW;
        if budget.is_spent() {
            return None;
        }
        if !self.comparing && !is_object(a) && !is_object(b) {
            budget.fuel -= 1;
            return Some(beam_cmp_in_heap(&ctx.heap, Some(atoms), a, b, true));
        }
        if !self.comparing {
            self.cmp.start_cmp(a, b, true);
            self.comparing = true;
        }
        let order = self.cmp.step(
            &ctx.heap,
            Some(atoms),
            &mut budget.fuel,
            &mut budget.byte_fuel,
        )?;
        self.comparing = false;
        Some(order)
    }

    /// Does work until `budget` is spent. `Err` is a bad list or a refused
    /// reservation; otherwise whether the result in `roots[SUB_RESULT]` is complete.
    fn run(
        &mut self,
        ctx: &mut BifCtx<'_>,
        atoms: &AtomTable,
        roots: &mut [RawWord],
        budget: &mut Budget,
    ) -> Result<bool, BifErr> {
        while !budget.is_spent() {
            match self.phase {
                SubtractPhase::Shape { at } => {
                    let cursor = roots[at];
                    if cursor.is_nil() {
                        return Ok(true);
                    }
                    roots[at] = cons_parts(ctx, cursor).ok_or(BifErr::BadArg)?.1;
                    budget.fuel -= 1;
                }
                SubtractPhase::Collect => {
                    let cursor = roots[SUB_RHS];
                    if cursor.is_nil() {
                        reserve(&mut self.merged, self.entries.len())?;
                        self.phase = SubtractPhase::Sort;
                        continue;
                    }
                    let (head, tail) = cons_parts(ctx, cursor).ok_or(BifErr::BadArg)?;
                    reserve(&mut self.entries, 1)?;
                    self.entries.push(Entry {
                        term: head,
                        count: 1,
                    });
                    roots[SUB_RHS] = tail;
                    budget.fuel -= 1;
                }
                SubtractPhase::Sort => self.merge_step(ctx, atoms, budget),
                SubtractPhase::Dedup => {
                    // `at` is the entry kept last, `to` the next one to look at.
                    let Some(next) = self.entries.get(self.to).copied() else {
                        self.entries.truncate(self.at + 1);
                        self.phase = SubtractPhase::Drop;
                        continue;
                    };
                    let last = self.entries[self.at];
                    match self.compare(ctx, atoms, (last.term, next.term), budget) {
                        None => break,
                        Some(Ordering::Equal) => self.entries[self.at].count += next.count,
                        Some(_) => {
                            self.at += 1;
                            self.entries[self.at] = next;
                        }
                    }
                    self.to += 1;
                }
                SubtractPhase::Drop => {
                    let search = match self.search {
                        Some(search) => search,
                        None => {
                            let cursor = roots[SUB_LHS];
                            if cursor.is_nil() {
                                self.entries = Vec::new_in(OriginAlloc::new());
                                self.phase = SubtractPhase::Build;
                                continue;
                            }
                            let (head, tail) = cons_parts(ctx, cursor).ok_or(BifErr::BadArg)?;
                            roots[SUB_LHS] = tail;
                            budget.fuel -= 1;
                            Search {
                                head,
                                lo: 0,
                                hi: self.entries.len(),
                            }
                        }
                    };
                    let Search {
                        head,
                        mut lo,
                        mut hi,
                    } = search;
                    let mut found = None;
                    while lo < hi && found.is_none() {
                        let mid = lo + (hi - lo) / 2;
                        let Some(order) =
                            self.compare(ctx, atoms, (self.entries[mid].term, head), budget)
                        else {
                            self.search = Some(Search { head, lo, hi });
                            return Ok(false);
                        };
                        match order {
                            Ordering::Less => lo = mid + 1,
                            Ordering::Greater => hi = mid,
                            Ordering::Equal => found = Some(mid),
                        }
                    }
                    self.search = None;
                    match found.map(|at| &mut self.entries[at]) {
                        Some(entry) if entry.count > 0 => entry.count -= 1,
                        _ => {
                            reserve(&mut self.kept, 1)?;
                            self.kept.push(head);
                        }
                    }
                }
                SubtractPhase::Build => {
                    let Some(head) = self.kept.pop() else {
                        return Ok(true);
                    };
                    roots[SUB_RESULT] = ctx.heap.alloc_cons(head, roots[SUB_RESULT]);
                    budget.fuel -= 1;
                }
            }
        }
        Ok(false)
    }

    /// One output entry of the bottom-up merge sort of `entries`: it merges
    /// pairs of runs `width` long into `merged`, then swaps the two and doubles
    /// the width. Equal entries keep their order.
    fn merge_step(&mut self, ctx: &BifCtx<'_>, atoms: &AtomTable, budget: &mut Budget) {
        let len = self.entries.len();
        if self.width >= len {
            self.merged = Vec::new_in(OriginAlloc::new());
            (self.at, self.to) = (0, 1);
            self.phase = SubtractPhase::Dedup;
            return;
        }
        if self.pair >= len {
            core::mem::swap(&mut self.entries, &mut self.merged);
            self.merged.clear();
            self.width *= 2;
            self.pair = 0;
            return;
        }
        let mid = (self.pair + self.width).min(len);
        let end = (self.pair + 2 * self.width).min(len);
        if !self.open {
            (self.at, self.to, self.open) = (self.pair, mid, true);
        }
        let take_right = if self.at == mid && self.to == end {
            self.pair = end;
            self.open = false;
            return;
        } else if self.at == mid {
            budget.fuel -= 1;
            true
        } else if self.to == end {
            budget.fuel -= 1;
            false
        } else {
            let pair = (self.entries[self.at].term, self.entries[self.to].term);
            match self.compare(ctx, atoms, pair, budget) {
                Some(order) => order == Ordering::Greater,
                None => return,
            }
        };
        let from = if take_right {
            &mut self.to
        } else {
            &mut self.at
        };
        // Room for every entry was reserved when collecting ended.
        self.merged.push(self.entries[*from]);
        *from += 1;
    }
}

/// The head and tail of a cons cell, or `None` for any other term.
fn cons_parts(ctx: &BifCtx<'_>, cell: RawWord) -> Option<(RawWord, RawWord)> {
    let &[head, tail] = ctx.heap.object_tail(cell, TAG_CONS)?.get(..2)? else {
        return None;
    };
    Some((head, tail))
}

impl CoreYieldingBif for Subtract {
    fn step(
        &mut self,
        ctx: &mut BifCtx<'_>,
        atoms: &AtomTable,
        _resources: &mut ColdResourceTable,
        roots: &mut ProcWordVec,
        reductions_budget: u32,
    ) -> CoreYieldStep {
        let mut budget = Budget::for_reductions(reductions_budget);
        match self.run(ctx, atoms, roots, &mut budget) {
            Err(err) => CoreYieldStep::Failed {
                err,
                culprit: RawWord::nil(),
                reductions: reductions_budget,
            },
            Ok(true) => CoreYieldStep::Complete {
                result: roots[SUB_RESULT],
                reductions: budget.reductions(),
            },
            Ok(false) => CoreYieldStep::BudgetExhausted {
                reductions: reductions_budget,
            },
        }
    }

    fn visit_roots(&mut self, visit: &mut dyn FnMut(&mut RawWord)) {
        for entry in self.entries.iter_mut().chain(&mut self.merged) {
            visit(&mut entry.term);
        }
        self.kept.iter_mut().for_each(&mut *visit);
        if let Some(search) = &mut self.search {
            visit(&mut search.head);
        }
        self.cmp.visit_roots(visit);
    }
}

/// `lists:subtract(Lhs, Rhs)`: completes inline for small operands, otherwise
/// yields in slices. Either list improper is `badarg`; `[]` as either operand
/// settles the call by checking the other spine alone, as OTP does.
pub fn subtract<'call>(
    ctx: &mut BifCtx<'call>,
    atoms: &AtomTable,
    lhs: RawWord,
    rhs: RawWord,
) -> BifRet<'call> {
    let is_list = |w: RawWord| w.is_nil() || is_cons_word(w);
    if !is_list(lhs) || !is_list(rhs) {
        return BifRet::err(BifErr::BadArg);
    }
    let (mut work, mut roots) = Subtract::new(lhs, rhs);
    let mut budget = Budget::inline();
    let complete = match work.run(ctx, atoms, &mut roots, &mut budget) {
        Ok(complete) => complete,
        Err(err) => return BifRet::err(err),
    };
    let extra = budget.reductions();
    if extra > 0 {
        ctx.charge_work(extra);
    }
    if complete {
        return BifRet::ok(BifVal::from_raw_unchecked_call(BIF_RAW, roots[SUB_RESULT]));
    }
    let mut parked = ProcWordVec::with_capacity_in(roots.len(), OriginAlloc::new());
    parked.extend_from_slice(&roots);
    yield_core_bif(Box::new(work), parked)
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
/// to `lo` in stack-buffered 4 KiB blocks. A bit-shifted binary is realigned one
/// block at a time.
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
        const BAD_RANGE: CoreYieldStep = CoreYieldStep::Failed {
            err: BifErr::BadArg,
            culprit: RawWord::nil(),
            reductions: 1,
        };
        let Some(left) = self.hi.checked_sub(self.lo).filter(|_| {
            read_whole_byte_len_in_heap(&ctx.heap, roots[LIST]).is_some_and(|len| self.hi <= len)
        }) else {
            return BAD_RANGE;
        };
        let max_bytes = (reductions_budget.max(1) as usize)
            .saturating_mul(B2L_BYTES_PER_RED)
            .min(left);
        let mut remaining = max_bytes;
        let mut acc = roots[ACC];
        let mut buf = [0u8; 4096];

        while remaining > 0 {
            let block_len = remaining.min(buf.len());
            let block_start = self.hi - block_len;
            {
                let Some(view) = read_binary_range_any_offset_in_heap(
                    &ctx.heap,
                    roots[LIST],
                    block_start,
                    block_len,
                ) else {
                    return BAD_RANGE;
                };
                buf[..block_len].copy_from_slice(view.as_slice());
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

#[cfg(test)]
mod reverse_tests {
    use super::*;
    use dreamvm_core_bif::RegionOwnerBifExt;
    use dreamvm_core_heap::RegionOwner;

    /// `cells` cons cells ending in `tail`.
    fn cells(ctx: &mut BifCtx<'_>, cells: usize, tail: RawWord) -> RawWord {
        (0..cells).fold(tail, |acc, i| {
            ctx.heap.alloc_cons(RawWord::small(i as i64), acc)
        })
    }

    /// An improper list fails `lists:reverse/2` with the walk it cost, inline and resumed.
    #[test]
    fn improper_list_failure_reports_the_cells_walked() {
        let mut owner = RegionOwner::with_capacity(1 << 14, 0);
        owner
            .with_bif_ctx(|ctx| {
                let improper = cells(ctx, 640, RawWord::small(9));
                assert_eq!(
                    reverse_cells_step(ctx, improper, RawWord::nil(), INLINE_LIST_CELLS).err(),
                    Some(640)
                );
                // The inline BIF charges what the walk cost, a reduction per 64 cells.
                let before = ctx.extra_reds;
                assert_eq!(
                    reverse(ctx, improper, RawWord::nil())
                        .into_result()
                        .map(|_| ()),
                    Err(BifErr::BadArg)
                );
                assert_eq!(ctx.extra_reds - before, 10);

                // A slice that gets through 128 cells before the bad tail reports 128 cells.
                let improper = cells(ctx, 128, RawWord::small(9));
                let mut roots = ProcWordVec::with_capacity_in(2, OriginAlloc::new());
                roots.push(improper);
                roots.push(RawWord::nil());
                let atoms = AtomTable::new();
                let mut resources = ColdResourceTable::new();
                match Reverse.step(ctx, &atoms, &mut resources, &mut roots, 1_000) {
                    CoreYieldStep::Failed { reductions, .. } => assert_eq!(reductions, 2),
                    _ => panic!("an improper list must fail"),
                }
            })
            .unwrap();
    }
}
