//! BIFs over iodata that work in slices across the caller's turns, as OTP's
//! yielding iolist engine does (`erl_iolist.c`).
//!
//! [`IoWalk`] steps through an iolist exactly as OTP's `generic_iolist_size`
//! and `generic_iolist_copy` do, counting the same yield units: one for each
//! list cell, one for each list end, and one for every 32 bytes a binary
//! copies; eight units are a reduction. A walk that runs out of units stops
//! where OTP would and resumes there, so a large argument gives up the turn
//! and bills OTP's reductions. The walk's position lives in the call's
//! rooted words.

use dreamvm_core_heap::binary::{BinView, alloc_binary_raw, read_binary};
use dreamvm_core_heap::cold_resources::ColdResourceTable;
use dreamvm_core_heap::region::{HeapMut, TurnRead};
use dreamvm_core_heap::{OriginAlloc, ProcWordVec};
use dreamvm_core_word::{
    AtomTable, HDR_HEAP_BIN, HDR_REFC_BIN, HDR_SUB_BIN, HDR_SUBTAG_MASK, RawWord, TAG_BOXED,
    TAG_CONS,
};

use crate::compat_v1_shim::{CoreYieldStep, CoreYieldingBif, yield_core_bif};
use crate::{BifCtx, BifErr, BifRet};

/// OTP's iolist yield units per reduction (`ERTS_IOLIST_SIZE_YIELDS_COUNT_PER_RED`).
pub const IOLIST_UNITS_PER_RED: u64 = 8;

/// Bytes a binary copies per yield unit (`ERTS_IOLIST_COPY_BITS_PER_YIELD_COUNT`).
const COPY_BYTES_PER_UNIT: usize = 32;

/// What a walk meets in an iolist.
enum Item<'a> {
    Byte(u8),
    Bytes(&'a [u8]),
}

/// Why a walk stopped.
pub enum Walked {
    /// The whole iolist was visited.
    Done,
    /// The slice's units ran out; the walk resumes where it stopped.
    Paused,
    /// The term is not iodata.
    NotIodata,
}

fn read<'a, 'call>(heap: &'a HeapMut<'call>) -> TurnRead<'a, 'call> {
    TurnRead::new(
        [&heap.young[..heap.young_top], &*heap.old, heap.lit, &[]],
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
/// bit offset, as OTP reads iodata (`ERTS_GET_BITSTRING`); `Err` otherwise.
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

/// A resumable walk over an iolist rooted at `roots[base]`; the lists still
/// to finish are stacked on the roots after it.
pub struct IoWalk {
    base: usize,
    /// Bytes of the bitstring at `roots[base]` already visited, when a copy
    /// stopped inside it.
    partial: Option<usize>,
    /// Whether binaries are visited as bytes to copy (OTP's copy pass) or
    /// only measured (its size pass).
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

    /// Walks the next `max` bytes of iodata, handing them to `sink` in runs,
    /// as OTP's `do_chksum` does: list cells cost nothing, and a binary is
    /// taken in part when the bytes run out. Returns why it stopped and the
    /// bytes it took.
    pub fn walk_bytes(
        &mut self,
        heap: &HeapMut<'_>,
        roots: &mut ProcWordVec,
        max: usize,
        mut sink: impl FnMut(&[u8]),
    ) -> (Walked, usize) {
        let r = read(heap);
        let mut left = max;
        let mut run: Vec<u8> = Vec::new();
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
                    run.push(b);
                    left -= 1;
                } else if head.tag() == TAG_CONS {
                    roots.push(tail);
                    obj = head;
                    continue;
                } else if !head.is_nil() {
                    sink(&run);
                    run.clear();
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
            sink(&run);
            run.clear();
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
        sink(&run);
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

    /// Walks up to `units` yield units, handing bytes to `sink`; returns why
    /// it stopped and the units it spent.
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
            // `L_start`: the cells of one list.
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
                            // Resume inside `head`, then the rest of this list.
                            roots.push(tail);
                            obj = head;
                            break 'walk Walked::Paused;
                        }
                        Err(()) => break 'walk Walked::NotIodata,
                    }
                }
                obj = tail;
            }
            // The list's end, or a resumed bitstring.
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

    /// Visits the bitstring `w`: measures it, or copies the rest of it as far
    /// as `left` units allow. `Ok(false)` when the copy stopped inside it.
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
        *left -= (rest.len() / COPY_BYTES_PER_UNIT) as i64;
        Ok(true)
    }
}

/// Reductions for `units` yield units of one slice (`(yc - 1) / 8 + 1`).
fn slice_reductions(units: u64) -> u32 {
    u32::try_from(units.saturating_sub(1) / IOLIST_UNITS_PER_RED + 1).unwrap_or(u32::MAX)
}

/// `iolist_to_binary/1` or `list_to_binary/1` of a list: OTP's size pass,
/// then its copy pass into a buffer of that size, then the binary.
pub struct IolistToBinary {
    walk: IoWalk,
    size: usize,
    sized: bool,
    buffer: Vec<u8>,
}

const ARG: usize = 0;
const WALK: usize = 1;

impl IolistToBinary {
    /// Continues building the binary of the iolist `list` in slices.
    pub fn start<'call>(list: RawWord) -> BifRet<'call> {
        let mut roots = ProcWordVec::with_capacity_in(4, OriginAlloc::new());
        roots.push(list);
        roots.push(list);
        yield_core_bif(
            Box::new(Self {
                walk: IoWalk::new(WALK, false),
                size: 0,
                sized: false,
                buffer: Vec::new(),
            }),
            roots,
        )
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
        let units = u64::from(reductions_budget) * IOLIST_UNITS_PER_RED;
        let size = &mut self.size;
        let buffer = &mut self.buffer;
        let (walked, spent) = if self.sized {
            self.walk.walk(&ctx.heap, roots, units, |item| match item {
                Item::Byte(b) => buffer.push(b),
                Item::Bytes(bs) => buffer.extend_from_slice(bs),
            })
        } else {
            self.walk.walk(&ctx.heap, roots, units, |item| match item {
                Item::Byte(_) => *size += 1,
                Item::Bytes(bs) => *size += bs.len(),
            })
        };
        let reductions = slice_reductions(spent);
        match walked {
            Walked::NotIodata => CoreYieldStep::Failed {
                err: BifErr::BadArg,
                culprit: RawWord::nil(),
                reductions,
            },
            Walked::Paused => CoreYieldStep::BudgetExhausted { reductions },
            Walked::Done if !self.sized => {
                self.sized = true;
                self.buffer = Vec::with_capacity(self.size);
                self.walk = IoWalk::new(WALK, true);
                roots[WALK] = roots[ARG];
                CoreYieldStep::Yielded { reductions }
            }
            Walked::Done => CoreYieldStep::Complete {
                result: alloc_binary_raw(&mut ctx.heap, &self.buffer),
                reductions,
            },
        }
    }

    fn trap_mfa(&self) -> Option<crate::compat_v1_shim::TrapMfa> {
        Some(("erts_internal", "list_to_bitstring_continue", 1))
    }
}

/// Yield units a call may walk in its own turn before it hands the work to
/// a continuation: a small iolist is built in place, as OTP builds it in the
/// call when its reductions suffice.
const INLINE_UNITS: u64 = 64 * IOLIST_UNITS_PER_RED;

/// `iolist_to_binary/1` or `list_to_binary/1` of the list `list`, billed
/// as OTP's size and copy passes are; a list too large for one call
/// continues in slices.
pub fn list_to_binary<'call>(ctx: &mut BifCtx<'call>, list: RawWord) -> BifRet<'call> {
    if list.is_nil() {
        return BifRet::ok(crate::BifVal::from_raw_unchecked_call(alloc_binary_raw(
            &mut ctx.heap,
            &[],
        )));
    }
    // OTP returns the binary of a one-binary list itself (`list_to_bitstring_bif`).
    if let Some(&[head, tail]) = ctx
        .heap
        .object_tail(list, TAG_CONS)
        .and_then(|c| c.get(..2))
        && tail.is_nil()
        && is_bitstring(&ctx.heap, head)
    {
        let r = read(&ctx.heap);
        if bitstring_bytes(&r, &ctx.heap, head).is_ok() {
            return BifRet::ok(crate::BifVal::from_raw_unchecked_call(head));
        }
    }
    let mut roots = ProcWordVec::with_capacity_in(4, OriginAlloc::new());
    roots.push(list);
    let mut size = 0usize;
    let mut walk = IoWalk::new(0, false);
    let (sized, size_units) = walk.walk(&ctx.heap, &mut roots, INLINE_UNITS, |item| match item {
        Item::Byte(_) => size += 1,
        Item::Bytes(bs) => size += bs.len(),
    });
    match sized {
        Walked::NotIodata => {
            crate::registry::charge_reductions(1 + slice_reductions(size_units));
            return BifRet::err(BifErr::BadArg);
        }
        Walked::Paused => return IolistToBinary::start(list),
        Walked::Done => {}
    }
    roots.clear();
    roots.push(list);
    let mut buffer = Vec::with_capacity(size);
    let mut walk = IoWalk::new(0, true);
    let (copied, copy_units) = walk.walk(&ctx.heap, &mut roots, u64::MAX / 2, |item| match item {
        Item::Byte(b) => buffer.push(b),
        Item::Bytes(bs) => buffer.extend_from_slice(bs),
    });
    if !matches!(copied, Walked::Done) {
        return BifRet::err(BifErr::BadArg);
    }
    crate::registry::charge_reductions(
        1 + slice_reductions(size_units) + slice_reductions(copy_units),
    );
    BifRet::ok(crate::BifVal::from_raw_unchecked_call(alloc_binary_raw(
        &mut ctx.heap,
        &buffer,
    )))
}

/// A checksum of iodata that OTP computes in slices (`do_chksum` in
/// `erl_bif_chksum.c`): each slice takes a number of bytes set by its
/// reductions, a slice that leaves bytes over bills all its reductions, and
/// the last bills what the checksum's BIF says for the bytes it took.
pub trait Checksum: Send + 'static {
    /// Bytes a slice of `reductions` may take.
    fn slice_bytes(reductions: u32) -> usize;
    /// What the last slice bills for its `bytes`.
    fn final_reductions(bytes: usize) -> u32;
    /// Adds `bytes` to the sum.
    fn update(&mut self, bytes: &[u8]);
    /// The BIF's result, once every byte is added.
    fn finish(&mut self, heap: &mut HeapMut<'_>) -> RawWord;
    /// The export the BIF traps to, when it is not its own.
    const TRAP_MFA: Option<crate::compat_v1_shim::TrapMfa>;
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
                reductions: C::final_reductions(bytes),
            },
        }
    }

    fn trap_mfa(&self) -> Option<crate::compat_v1_shim::TrapMfa> {
        C::TRAP_MFA
    }
}

/// Reductions a checksum may spend in the call before it hands its work to
/// a continuation.
const INLINE_CHECKSUM_REDUCTIONS: u32 = 64;

/// The checksum `sum` of the iodata `data`: in the call when it is small,
/// otherwise in slices across the caller's turns.
pub fn checksum_bif<'call, C: Checksum>(
    ctx: &mut BifCtx<'call>,
    data: RawWord,
    mut sum: C,
    fresh: impl FnOnce() -> C,
) -> BifRet<'call> {
    let mut roots = ProcWordVec::with_capacity_in(4, OriginAlloc::new());
    roots.push(data);
    let mut walk = IoWalk::new(0, true);
    let (walked, bytes) = walk.walk_bytes(
        &ctx.heap,
        &mut roots,
        C::slice_bytes(INLINE_CHECKSUM_REDUCTIONS),
        |run| sum.update(run),
    );
    match walked {
        Walked::Done => {
            crate::registry::charge_reductions(1 + C::final_reductions(bytes));
            BifRet::ok(crate::BifVal::from_raw_unchecked_call(
                sum.finish(&mut ctx.heap),
            ))
        }
        Walked::NotIodata => {
            crate::registry::charge_reductions(1 + C::final_reductions(bytes));
            BifRet::err(BifErr::BadArg)
        }
        Walked::Paused => {
            // Start again in slices; the call's own work is not billed.
            let mut roots = ProcWordVec::with_capacity_in(4, OriginAlloc::new());
            roots.push(data);
            yield_core_bif(
                Box::new(ChecksumBif {
                    walk: IoWalk::new(0, true),
                    sum: fresh(),
                }),
                roots,
            )
        }
    }
}
