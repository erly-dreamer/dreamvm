//! Cooperative chunked `iolist_to_binary/1`, `list_to_binary/1`, and streaming
//! checksum BIFs over large iodata inputs.
//!
//! Inputs up to `16_384` list cells / `64 KiB` run inline; larger inputs yield
//! across turns and report their real public BIF MFA.

use dreamvm_core_heap::binary::{
    BinView, alloc_binary_raw, read_binary_range_any_offset_in_heap, read_whole_byte_len_in_heap,
};
use dreamvm_core_heap::cold_resources::ColdResourceTable;
use dreamvm_core_heap::region::HeapMut;
use dreamvm_core_heap::{OriginAlloc, ProcWordVec};
use dreamvm_core_word::{AtomTable, RawWord, TAG_CONS};

use dreamvm_core_bif::yielding::{CoreYieldStep, CoreYieldingBif, yield_core_bif};
use dreamvm_core_bif::{BIF_RAW, BifCtx, BifErr, BifRet};

/// Iolist work units per reduction (`>> 4`).
const IOLIST_UNITS_PER_RED_SHIFT: u32 = 4;
/// Number of iolist traversal work units billed per reduction.
pub const IOLIST_UNITS_PER_RED: u64 = 1 << IOLIST_UNITS_PER_RED_SHIFT;
/// Bytes copied per iolist work unit (`>> 5`).
const COPY_BYTES_PER_UNIT_SHIFT: u32 = 5;
const COPY_BYTES_PER_UNIT: usize = 1 << COPY_BYTES_PER_UNIT_SHIFT;
/// Maximum units walked inline (`16_384` cells / `~512 KiB` copy units, capped at `64 KiB` bytes).
const INLINE_IOLIST_UNITS: u64 = 16_384;
const INLINE_IOLIST_BYTES: usize = 65_536;
/// Maximum checksum bytes processed inline (`64 KiB`).
const INLINE_CHECKSUM_BYTES: usize = 65_536;

/// What a walk meets in an iolist.
enum Item<'a> {
    Byte(u8),
    Bytes(&'a [u8]),
}

/// Why a walk stopped.
pub enum Walked {
    /// The whole iolist was visited.
    Done,
    /// The slice's budget ran out; the walk resumes where it stopped.
    Paused,
    /// The term is not iodata.
    NotIodata,
}

/// Whether `w` is a list cell, in a heap space or in the overflow space.
#[inline]
fn is_cons(w: RawWord) -> bool {
    w.tag() == TAG_CONS || matches!(w.as_overflow_ref(), Some((TAG_CONS, _)))
}

/// Whether `w` is a bitstring of whole bytes, at any bit offset, which
/// `iolist_to_binary/1` returns as it is.
#[must_use]
pub fn is_whole_byte_bitstring(heap: &HeapMut<'_>, w: RawWord) -> bool {
    read_whole_byte_len_in_heap(heap, w).is_some()
}

/// A resumable walk over an iolist rooted at `roots[base]`; enclosing list
/// tails live in `roots[base + 1..]`.
pub struct IoWalk {
    base: usize,
    /// Bytes already taken from the binary the walk paused inside.
    partial: usize,
}

impl IoWalk {
    /// A walk of the term at `roots[base]`, which must be the last root.
    #[must_use]
    pub fn new(base: usize) -> Self {
        Self { base, partial: 0 }
    }

    /// Walks up to `max` bytes of iodata, feeding contiguous runs into `sink`.
    pub fn walk_bytes(
        &mut self,
        heap: &HeapMut<'_>,
        roots: &mut ProcWordVec,
        max: usize,
        mut sink: impl FnMut(&[u8]),
    ) -> (Walked, usize) {
        let mut left = max;
        let mut run = [0u8; 4096];
        let mut run_len = 0usize;
        let mut obj = roots[self.base];
        let outcome = 'walk: loop {
            while is_cons(obj) {
                let Some(&[head, tail]) = heap.object_tail(obj, TAG_CONS).and_then(|c| c.get(..2))
                else {
                    break 'walk Walked::NotIodata;
                };
                if let Some(b) = head.as_small() {
                    let Ok(b) = u8::try_from(b) else {
                        break 'walk Walked::NotIodata;
                    };
                    if left == 0 {
                        break 'walk Walked::Paused;
                    }
                    run[run_len] = b;
                    run_len += 1;
                    left -= 1;
                    if run_len == run.len() {
                        sink(&run[..run_len]);
                        run_len = 0;
                    }
                } else if is_cons(head) {
                    roots.push(tail);
                    obj = head;
                    continue;
                } else if !head.is_nil() {
                    if run_len > 0 {
                        sink(&run[..run_len]);
                        run_len = 0;
                    }
                    match self.take_bytes(heap, head, &mut left, &mut sink) {
                        Ok(true) => {}
                        Ok(false) => {
                            roots.push(tail);
                            obj = head;
                            break 'walk Walked::Paused;
                        }
                        Err(()) => break 'walk Walked::NotIodata,
                    }
                }
                obj = tail;
            }
            if run_len > 0 {
                sink(&run[..run_len]);
                run_len = 0;
            }
            if !obj.is_nil() {
                match self.take_bytes(heap, obj, &mut left, &mut sink) {
                    Ok(true) => {}
                    Ok(false) => break 'walk Walked::Paused,
                    Err(()) => break 'walk Walked::NotIodata,
                }
            }
            if roots.len() == self.base + 1 {
                break 'walk Walked::Done;
            }
            obj = roots.pop().unwrap_or(RawWord::nil());
        };
        if run_len > 0 {
            sink(&run[..run_len]);
        }
        roots[self.base] = obj;
        (outcome, max - left)
    }

    /// The next at most `max` bytes of the binary `w`, realigning only those,
    /// and whether they reach its end; `Err` when `w` is not a whole-byte binary.
    fn next_slice<'h>(
        &mut self,
        heap: &'h HeapMut<'_>,
        w: RawWord,
        max: usize,
    ) -> Result<(BinView<'h>, bool), ()> {
        let len = read_whole_byte_len_in_heap(heap, w).ok_or(())?;
        let from = self.partial.min(len);
        let step = (len - from).min(max);
        let view = read_binary_range_any_offset_in_heap(heap, w, from, step).ok_or(())?;
        let ended = from + step == len;
        self.partial = if ended { 0 } else { from + step };
        Ok((view, ended))
    }

    /// Takes the rest of the binary `w`, or as much as `left` allows;
    /// `Ok(false)` when it stopped inside it.
    fn take_bytes(
        &mut self,
        heap: &HeapMut<'_>,
        w: RawWord,
        left: &mut usize,
        sink: &mut impl FnMut(&[u8]),
    ) -> Result<bool, ()> {
        let (view, ended) = self.next_slice(heap, w, *left)?;
        let bytes = view.as_slice();
        sink(bytes);
        *left -= bytes.len();
        Ok(ended)
    }

    /// Walks up to `units` work units, handing bytes to `sink`.
    fn walk(
        &mut self,
        heap: &HeapMut<'_>,
        roots: &mut ProcWordVec,
        units: u64,
        mut sink: impl FnMut(Item<'_>),
    ) -> (Walked, u64) {
        let mut left = units as i64;
        let mut obj = roots[self.base];
        let outcome = 'walk: loop {
            while is_cons(obj) {
                left -= 1;
                if left <= 0 {
                    break 'walk Walked::Paused;
                }
                let Some(&[head, tail]) = heap.object_tail(obj, TAG_CONS).and_then(|c| c.get(..2))
                else {
                    break 'walk Walked::NotIodata;
                };
                if let Some(b) = head.as_small() {
                    let Ok(b) = u8::try_from(b) else {
                        break 'walk Walked::NotIodata;
                    };
                    sink(Item::Byte(b));
                } else if is_cons(head) {
                    roots.push(tail);
                    obj = head;
                    continue;
                } else if !head.is_nil() {
                    match self.bitstring(heap, head, &mut left, &mut sink) {
                        Ok(true) => {}
                        Ok(false) => {
                            roots.push(tail);
                            obj = head;
                            break 'walk Walked::Paused;
                        }
                        Err(()) => break 'walk Walked::NotIodata,
                    }
                }
                obj = tail;
            }
            left -= 1;
            if left <= 0 {
                break 'walk Walked::Paused;
            }
            if !obj.is_nil() {
                match self.bitstring(heap, obj, &mut left, &mut sink) {
                    Ok(true) => {}
                    Ok(false) => break 'walk Walked::Paused,
                    Err(()) => break 'walk Walked::NotIodata,
                }
            }
            if roots.len() == self.base + 1 {
                break 'walk Walked::Done;
            }
            obj = roots.pop().unwrap_or(RawWord::nil());
        };
        roots[self.base] = obj;
        let spent = (units as i64 - left.max(0)).max(0) as u64;
        (outcome, spent)
    }

    fn bitstring(
        &mut self,
        heap: &HeapMut<'_>,
        w: RawWord,
        left: &mut i64,
        sink: &mut impl FnMut(Item<'_>),
    ) -> Result<bool, ()> {
        let limit = ((*left).max(0) as usize)
            .saturating_add(1)
            .saturating_mul(COPY_BYTES_PER_UNIT);
        let (view, ended) = self.next_slice(heap, w, limit)?;
        let bytes = view.as_slice();
        sink(Item::Bytes(bytes));
        if ended {
            *left -= (bytes.len() >> COPY_BYTES_PER_UNIT_SHIFT) as i64;
        } else {
            *left = 0;
        }
        Ok(ended)
    }
}

#[inline]
fn slice_reductions(units: u64) -> u32 {
    u32::try_from(units >> IOLIST_UNITS_PER_RED_SHIFT).unwrap_or(u32::MAX)
}

/// Chunked `iolist_to_binary/1` or `list_to_binary/1` continuation.
pub struct IolistToBinary {
    walk: IoWalk,
    buffer: Vec<u8>,
}

const WALK: usize = 0;

impl IolistToBinary {
    fn resume<'call>(walk: IoWalk, buffer: Vec<u8>, roots: ProcWordVec) -> BifRet<'call> {
        yield_core_bif(Box::new(Self { walk, buffer }), roots)
    }
}

impl CoreYieldingBif for IolistToBinary {
    fn step(
        &mut self,
        ctx: &mut BifCtx<'_>,
        _atoms: &AtomTable,
        _resources: &mut ColdResourceTable,
        roots: &mut ProcWordVec,
        reductions_budget: u32,
    ) -> CoreYieldStep {
        let units = u64::from(reductions_budget.max(1)) << IOLIST_UNITS_PER_RED_SHIFT;
        let quota_cap = if dreamvm_core_heap::quota::has_active_isolate_quota() {
            dreamvm_core_heap::quota::with_current_isolate_quota(|acct| {
                acct.quota()
                    .max_binary_bytes
                    .min(acct.quota().max_total_bytes)
            })
            .unwrap_or(usize::MAX)
        } else {
            usize::MAX
        };
        let mut quota_overflow_len = None;
        let buffer = &mut self.buffer;
        let (walked, spent) = self.walk.walk(&ctx.heap, roots, units, |item| {
            if quota_overflow_len.is_some() {
                return;
            }
            let add_len = match item {
                Item::Byte(_) => 1,
                Item::Bytes(bs) => bs.len(),
            };
            let next_len = buffer.len().saturating_add(add_len);
            if next_len > dreamvm_core_heap::binary::ON_HEAP_BIN_LIMIT && next_len > quota_cap {
                quota_overflow_len = Some(next_len);
                return;
            }
            match item {
                Item::Byte(b) => buffer.push(b),
                Item::Bytes(bs) => buffer.extend_from_slice(bs),
            }
        });
        let reductions = slice_reductions(spent);
        if matches!(walked, Walked::NotIodata) {
            return CoreYieldStep::Failed {
                err: BifErr::BadArg,
                culprit: RawWord::nil(),
                reductions: reductions.max(1),
            };
        }
        if let Some(attempted) = quota_overflow_len {
            let _ = dreamvm_core_heap::binary::check_offheap_binary_quota(attempted);
            return CoreYieldStep::Failed {
                err: BifErr::SystemLimit,
                culprit: RawWord::nil(),
                reductions: reductions.max(1),
            };
        }
        match walked {
            Walked::NotIodata => unreachable!(),
            Walked::Paused => {
                if self.buffer.len() > dreamvm_core_heap::binary::ON_HEAP_BIN_LIMIT
                    && dreamvm_core_heap::binary::check_offheap_binary_quota(self.buffer.len())
                        .is_err()
                {
                    return CoreYieldStep::Failed {
                        err: BifErr::SystemLimit,
                        culprit: RawWord::nil(),
                        reductions: reductions.max(1),
                    };
                }
                CoreYieldStep::BudgetExhausted {
                    reductions: reductions_budget,
                }
            }
            Walked::Done => {
                match dreamvm_core_heap::binary::try_alloc_binary_raw(&mut ctx.heap, &self.buffer) {
                    Ok(result) => CoreYieldStep::Complete { result, reductions },
                    Err(_) => CoreYieldStep::Failed {
                        err: BifErr::SystemLimit,
                        culprit: RawWord::nil(),
                        reductions: reductions.max(1),
                    },
                }
            }
        }
    }
}

/// `iolist_to_binary/1` or `list_to_binary/1` over `list`: single-pass inline
/// copy up to `16_384` units / `64 KiB`, resuming cooperatively only when
/// larger.
pub fn list_to_binary<'call>(ctx: &mut BifCtx<'call>, list: RawWord) -> BifRet<'call> {
    if list.is_nil() {
        return BifRet::ok(dreamvm_core_bif::BifVal::from_raw_unchecked_call(
            BIF_RAW,
            alloc_binary_raw(&mut ctx.heap, &[]),
        ));
    }
    if let Some(&[head, tail]) = ctx
        .heap
        .object_tail(list, TAG_CONS)
        .and_then(|c| c.get(..2))
        && tail.is_nil()
        && is_whole_byte_bitstring(&ctx.heap, head)
    {
        return BifRet::ok(dreamvm_core_bif::BifVal::from_raw_unchecked_call(
            BIF_RAW, head,
        ));
    }
    let quota_cap = if dreamvm_core_heap::quota::has_active_isolate_quota() {
        dreamvm_core_heap::quota::with_current_isolate_quota(|acct| {
            acct.quota()
                .max_binary_bytes
                .min(acct.quota().max_total_bytes)
        })
        .unwrap_or(usize::MAX)
    } else {
        usize::MAX
    };
    let mut quota_overflow_len = None;
    let mut roots = ProcWordVec::with_capacity_in(4, OriginAlloc::new());
    roots.push(list);
    let mut buffer = Vec::new();
    let mut walk = IoWalk::new(WALK);
    let inline_units = INLINE_IOLIST_UNITS.min((INLINE_IOLIST_BYTES / COPY_BYTES_PER_UNIT) as u64);
    let (copied, copy_units) = walk.walk(&ctx.heap, &mut roots, inline_units, |item| {
        if quota_overflow_len.is_some() {
            return;
        }
        let add_len = match item {
            Item::Byte(_) => 1,
            Item::Bytes(bs) => bs.len(),
        };
        let next_len = buffer.len().saturating_add(add_len);
        if next_len > dreamvm_core_heap::binary::ON_HEAP_BIN_LIMIT && next_len > quota_cap {
            quota_overflow_len = Some(next_len);
            return;
        }
        match item {
            Item::Byte(b) => buffer.push(b),
            Item::Bytes(bs) => buffer.extend_from_slice(bs),
        }
    });
    let extra = slice_reductions(copy_units);
    if extra > 0 {
        ctx.charge_work(extra);
    }
    if matches!(copied, Walked::NotIodata) {
        return BifRet::err(BifErr::BadArg);
    }
    if let Some(attempted) = quota_overflow_len {
        let _ = dreamvm_core_heap::binary::check_offheap_binary_quota(attempted);
        return BifRet::err(BifErr::SystemLimit);
    }
    match copied {
        Walked::NotIodata => unreachable!(),
        Walked::Paused => {
            if buffer.len() > dreamvm_core_heap::binary::ON_HEAP_BIN_LIMIT
                && dreamvm_core_heap::binary::check_offheap_binary_quota(buffer.len()).is_err()
            {
                return BifRet::err(BifErr::SystemLimit);
            }
            IolistToBinary::resume(walk, buffer, roots)
        }
        Walked::Done => {
            match dreamvm_core_heap::binary::try_alloc_binary_raw(&mut ctx.heap, &buffer) {
                Ok(raw) => BifRet::ok(dreamvm_core_bif::BifVal::from_raw_unchecked_call(
                    BIF_RAW, raw,
                )),
                Err(_) => BifRet::err(BifErr::SystemLimit),
            }
        }
    }
}

/// A streaming checksum over iodata that runs inline up to `64 KiB` and
/// yields cooperatively across turns for larger inputs.
pub trait Checksum: Send + 'static {
    /// Bytes a slice of `reductions` may process.
    fn slice_bytes(reductions: u32) -> usize;
    /// Reductions billed for `bytes` processed in the final slice.
    fn final_reductions(bytes: usize) -> u32;
    /// Feeds `bytes` into the running digest.
    fn update(&mut self, bytes: &[u8]);
    /// Materializes the finished digest onto `heap`.
    fn finish(&mut self, heap: &mut HeapMut<'_>) -> RawWord;
}

/// A [`Checksum`] BIF in progress over the iodata at `roots[0]`.
pub struct ChecksumBif<C> {
    walk: IoWalk,
    sum: C,
}

impl<C: Checksum> CoreYieldingBif for ChecksumBif<C> {
    fn step(
        &mut self,
        ctx: &mut BifCtx<'_>,
        _atoms: &AtomTable,
        _resources: &mut ColdResourceTable,
        roots: &mut ProcWordVec,
        reductions_budget: u32,
    ) -> CoreYieldStep {
        let sum = &mut self.sum;
        let (walked, bytes) =
            self.walk
                .walk_bytes(&ctx.heap, roots, C::slice_bytes(reductions_budget), |run| {
                    sum.update(run)
                });
        match walked {
            Walked::Done => CoreYieldStep::Complete {
                result: self.sum.finish(&mut ctx.heap),
                reductions: C::final_reductions(bytes),
            },
            Walked::Paused => CoreYieldStep::BudgetExhausted {
                reductions: reductions_budget,
            },
            Walked::NotIodata => CoreYieldStep::Failed {
                err: BifErr::BadArg,
                culprit: RawWord::nil(),
                reductions: C::final_reductions(bytes).max(1),
            },
        }
    }
}

/// Computes checksum `sum` over iodata `data`: inline up to `64 KiB`, then
/// continues the live walk in slices across turns without restarting.
pub fn checksum_bif<'call, C: Checksum>(
    ctx: &mut BifCtx<'call>,
    data: RawWord,
    mut sum: C,
) -> BifRet<'call> {
    let mut roots = ProcWordVec::with_capacity_in(4, OriginAlloc::new());
    roots.push(data);
    let mut walk = IoWalk::new(0);
    let (walked, bytes) = walk.walk_bytes(&ctx.heap, &mut roots, INLINE_CHECKSUM_BYTES, |run| {
        sum.update(run)
    });
    let extra = C::final_reductions(bytes);
    if extra > 0 {
        ctx.charge_work(extra);
    }
    match walked {
        Walked::Done => BifRet::ok(dreamvm_core_bif::BifVal::from_raw_unchecked_call(
            BIF_RAW,
            sum.finish(&mut ctx.heap),
        )),
        Walked::NotIodata => BifRet::err(BifErr::BadArg),
        Walked::Paused => yield_core_bif(Box::new(ChecksumBif { walk, sum }), roots),
    }
}
