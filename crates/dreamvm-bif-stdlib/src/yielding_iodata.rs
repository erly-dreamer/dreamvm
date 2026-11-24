//! Cooperative chunked `iolist_to_binary/1`, `list_to_binary/1`, and streaming
//! checksum BIFs over large iodata inputs.
//!
//! Inputs up to `16_384` list cells / `64 KiB` run inline; larger inputs yield
//! across turns and report their real public BIF MFA.

use dreamvm_core_heap::binary::{BinView, alloc_binary_raw, read_binary};
use dreamvm_core_heap::cold_resources::ColdResourceTable;
use dreamvm_core_heap::region::{HeapMut, TurnRead};
use dreamvm_core_heap::{OriginAlloc, ProcWordVec};
use dreamvm_core_word::{
    AtomTable, HDR_HEAP_BIN, HDR_REFC_BIN, HDR_SUB_BIN, HDR_SUBTAG_MASK, RawWord, TAG_BOXED,
    TAG_CONS,
};

use dreamvm_core_bif::yielding::{CoreYieldStep, CoreYieldingBif, yield_core_bif};
use dreamvm_core_bif::{BifCtx, BifErr, BifRet};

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

fn read<'a, 'call>(heap: &'a HeapMut<'call>) -> TurnRead<'a, 'call> {
    TurnRead::new(
        [&heap.young[..heap.young_top], heap.old, heap.lit, &[]],
        heap.bins,
    )
}

/// Whether `w` is a bitstring, by its header.
fn is_bitstring(heap: &HeapMut<'_>, w: RawWord) -> bool {
    heap.object_tail(w, TAG_BOXED)
        .and_then(|t| t.first())
        .is_some_and(|h| {
            matches!(
                h.0 & HDR_SUBTAG_MASK,
                HDR_HEAP_BIN | HDR_REFC_BIN | HDR_SUB_BIN
            )
        })
}

/// The bytes of the bitstring `w` when it is a whole number of bytes, at any
/// bit offset; `Err` otherwise.
fn bitstring_bytes<'r>(
    r: &'r TurnRead<'r, '_>,
    heap: &HeapMut<'_>,
    w: RawWord,
) -> Result<BinView<'r>, ()> {
    if let Some(view) = read_binary(r, r.brand(w)) {
        return Ok(view);
    }
    crate::oracle_bifs::read_whole_binary_bytes(heap, w)
        .map(BinView::Owned)
        .ok_or(())
}

/// Whether `w` is a bitstring of whole bytes, at any bit offset, which
/// `iolist_to_binary/1` returns as it is.
#[must_use]
pub fn is_whole_byte_bitstring(heap: &HeapMut<'_>, w: RawWord) -> bool {
    is_bitstring(heap, w) && bitstring_bytes(&read(heap), heap, w).is_ok()
}

/// A resumable walk over an iolist rooted at `roots[base]`; enclosing list
/// tails live in `roots[base + 1..]`.
pub struct IoWalk {
    base: usize,
    partial: Option<usize>,
    copying: bool,
}

impl IoWalk {
    /// A walk of the term at `roots[base]`, which must be the last root.
    #[must_use]
    pub fn new(base: usize, copying: bool) -> Self {
        Self {
            base,
            partial: None,
            copying,
        }
    }

    /// Walks up to `max` bytes of iodata, feeding contiguous runs into `sink`.
    pub fn walk_bytes(
        &mut self,
        heap: &HeapMut<'_>,
        roots: &mut ProcWordVec,
        max: usize,
        mut sink: impl FnMut(&[u8]),
    ) -> (Walked, usize) {
        let r = read(heap);
        let mut left = max;
        let mut run = [0u8; 4096];
        let mut run_len = 0usize;
        let mut obj = roots[self.base];
        let outcome = 'walk: loop {
            while obj.tag() == TAG_CONS {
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
                } else if head.tag() == TAG_CONS {
                    roots.push(tail);
                    obj = head;
                    continue;
                } else if !head.is_nil() {
                    if run_len > 0 {
                        sink(&run[..run_len]);
                        run_len = 0;
                    }
                    match self.take_bytes(&r, heap, head, &mut left, &mut sink) {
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
                match self.take_bytes(&r, heap, obj, &mut left, &mut sink) {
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

    /// Takes the rest of the binary `w`, or as much as `left` allows;
    /// `Ok(false)` when it stopped inside it.
    fn take_bytes(
        &mut self,
        r: &TurnRead<'_, '_>,
        heap: &HeapMut<'_>,
        w: RawWord,
        left: &mut usize,
        sink: &mut impl FnMut(&[u8]),
    ) -> Result<bool, ()> {
        if !is_bitstring(heap, w) {
            return Err(());
        }
        let view = bitstring_bytes(r, heap, w)?;
        let bytes = view.as_slice();
        let from = self.partial.take().unwrap_or(0).min(bytes.len());
        let rest = &bytes[from..];
        if rest.len() > *left {
            sink(&rest[..*left]);
            self.partial = Some(from + *left);
            *left = 0;
            return Ok(false);
        }
        sink(rest);
        *left -= rest.len();
        Ok(true)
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
        let r = read(heap);
        let outcome = 'walk: loop {
            while obj.tag() == TAG_CONS {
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
                } else if head.tag() == TAG_CONS {
                    roots.push(tail);
                    obj = head;
                    continue;
                } else if !head.is_nil() {
                    match self.bitstring(&r, heap, head, &mut left, &mut sink) {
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
                match self.bitstring(&r, heap, obj, &mut left, &mut sink) {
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
        r: &TurnRead<'_, '_>,
        heap: &HeapMut<'_>,
        w: RawWord,
        left: &mut i64,
        sink: &mut impl FnMut(Item<'_>),
    ) -> Result<bool, ()> {
        if !is_bitstring(heap, w) {
            return Err(());
        }
        let view = bitstring_bytes(r, heap, w)?;
        let bytes = view.as_slice();
        if !self.copying {
            sink(Item::Bytes(bytes));
            return Ok(true);
        }
        let from = self.partial.take().unwrap_or(0);
        let rest = &bytes[from.min(bytes.len())..];
        let limit = ((*left).max(0) as usize)
            .saturating_add(1)
            .saturating_mul(COPY_BYTES_PER_UNIT);
        if rest.len() > limit {
            sink(Item::Bytes(&rest[..limit]));
            self.partial = Some(from + limit);
            *left = 0;
            return Ok(false);
        }
        sink(Item::Bytes(rest));
        *left -= (rest.len() >> COPY_BYTES_PER_UNIT_SHIFT) as i64;
        Ok(true)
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
            alloc_binary_raw(&mut ctx.heap, &[]),
        ));
    }
    if let Some(&[head, tail]) = ctx
        .heap
        .object_tail(list, TAG_CONS)
        .and_then(|c| c.get(..2))
        && tail.is_nil()
        && is_bitstring(&ctx.heap, head)
    {
        let r = read(&ctx.heap);
        if bitstring_bytes(&r, &ctx.heap, head).is_ok() {
            return BifRet::ok(dreamvm_core_bif::BifVal::from_raw_unchecked_call(head));
        }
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
    let mut walk = IoWalk::new(WALK, true);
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
                Ok(raw) => BifRet::ok(dreamvm_core_bif::BifVal::from_raw_unchecked_call(raw)),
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
    let mut walk = IoWalk::new(0, true);
    let (walked, bytes) = walk.walk_bytes(&ctx.heap, &mut roots, INLINE_CHECKSUM_BYTES, |run| {
        sum.update(run)
    });
    let extra = C::final_reductions(bytes);
    if extra > 0 {
        ctx.charge_work(extra);
    }
    match walked {
        Walked::Done => BifRet::ok(dreamvm_core_bif::BifVal::from_raw_unchecked_call(
            sum.finish(&mut ctx.heap),
        )),
        Walked::NotIodata => BifRet::err(BifErr::BadArg),
        Walked::Paused => yield_core_bif(Box::new(ChecksumBif { walk, sum }), roots),
    }
}
