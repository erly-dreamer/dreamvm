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

use dreamvm_core_heap::binary::{alloc_binary_raw, read_binary};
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
        let Some(view) = read_binary(r, r.brand(w)) else {
            // A bitstring that is not a whole number of bytes.
            return Err(());
        };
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
        if read_binary(&r, r.brand(head)).is_some() {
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
