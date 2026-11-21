//! `binary:split/2,3` and `binary:matches/2,3` over a large subject, searched
//! and built across the caller's turns as OTP's trapping binary searches are
//! (`erl_bif_binary.c`).
//!
//! The subject stays rooted and is read again each slice; the search keeps
//! only offsets. OTP's single-pattern search finds the needle's last byte
//! with `memchr`, billing a unit for each whole eight bytes it passes and one
//! to verify the alignment, ten units a reduction (`bm_find_all_non_overlapping`,
//! `MC_LOOP_FACTOR`, `BM_LOOP_FACTOR`); its Aho-Corasick search bills a
//! reduction for about fifty bytes. Building the result bills a reduction for
//! each 64 parts.

use dreamvm_core_heap::binary::{extract_otp_bitstring_raw, read_binary};
use dreamvm_core_heap::cold_resources::ColdResourceTable;
use dreamvm_core_heap::region::{HeapMut, TurnRead};
use dreamvm_core_heap::{OriginAlloc, ProcWordVec};
use dreamvm_core_word::{AtomTable, RawWord};

use crate::compat_v1_shim::{CoreYieldStep, CoreYieldingBif, yield_core_bif};
use crate::{BifCtx, BifErr, BifRet};

/// Search cost per reduction, in eighths of a unit: ten units a reduction.
const EIGHTHS_PER_RED: u64 = 80;
/// Result parts built per reduction.
const PARTS_PER_RED: u64 = 64;
/// The largest search scope searched in the call itself.
const INLINE_BYTES: usize = 4096;

/// What the search produces.
#[derive(Clone, Copy)]
pub enum SearchKind {
    /// `binary:matches`: `{Pos, Len}` for each match.
    Matches,
    /// `binary:split`: the parts between matches.
    Split {
        global: bool,
        trim: bool,
        trim_all: bool,
    },
}

/// A binary search and result build in slices.
pub struct BinarySearch {
    pats: Vec<Vec<u8>>,
    kind: SearchKind,
    cursor: usize,
    end: usize,
    found: Vec<(usize, usize)>,
    /// Search cost not yet billed, in eighths.
    carry: u64,
    searching: bool,
    /// For a build: the parts or matches still to cons, last first.
    pending: Vec<(usize, usize)>,
}

const SUBJECT: usize = 0;
const ACC: usize = 1;

fn read<'a, 'call>(heap: &'a HeapMut<'call>) -> TurnRead<'a, 'call> {
    TurnRead::new(
        [&heap.young[..heap.young_top], &*heap.old, heap.lit, &[]],
        heap.bins,
    )
}

/// The earliest match starting in `subj[from..start_limit]`, longest first
/// at one position, of a pattern ending by `end`.
fn find(
    subj: &[u8],
    from: usize,
    start_limit: usize,
    end: usize,
    pats: &[Vec<u8>],
) -> Option<(usize, usize)> {
    if let [p] = pats {
        let first = p[0];
        let mut pos = from;
        while pos < start_limit {
            let at = pos + subj[pos..start_limit].iter().position(|&b| b == first)?;
            if at + p.len() <= end && subj[at..at + p.len()] == p[..] {
                return Some((at, p.len()));
            }
            pos = at + 1;
        }
        return None;
    }
    (from..start_limit).find_map(|pos| {
        pats.iter()
            .filter(|p| pos + p.len() <= end && subj[pos..pos + p.len()] == p[..])
            .map(Vec::len)
            .max()
            .map(|len| (pos, len))
    })
}

impl BinarySearch {
    /// Searches `subject` for `pats` within `start..end`: in the call when
    /// the subject is small, otherwise in slices across the caller's turns.
    pub fn start<'call>(
        ctx: &mut BifCtx<'call>,
        subject: RawWord,
        pats: Vec<Vec<u8>>,
        kind: SearchKind,
        start: usize,
        end: usize,
    ) -> BifRet<'call> {
        let mut search = Self {
            pats,
            kind,
            cursor: start,
            end,
            found: Vec::new(),
            carry: 0,
            searching: true,
            pending: Vec::new(),
        };
        let mut roots = ProcWordVec::with_capacity_in(2, OriginAlloc::new());
        roots.push(subject);
        roots.push(RawWord::nil());
        if end - start <= INLINE_BYTES {
            let mut reductions = 0u32;
            loop {
                match search.run(ctx, &mut roots, u32::MAX / 128) {
                    CoreYieldStep::Complete {
                        result,
                        reductions: r,
                    } => {
                        crate::registry::charge_reductions(1 + reductions + r);
                        return BifRet::ok(crate::BifVal::from_raw_unchecked_call(result));
                    }
                    CoreYieldStep::Yielded { reductions: r }
                    | CoreYieldStep::BudgetExhausted { reductions: r } => reductions += r,
                    _ => return BifRet::err(BifErr::BadArg),
                }
            }
        }
        yield_core_bif(Box::new(search), roots)
    }

    /// Bills `eighths` more search cost, carrying the remainder.
    fn bill(&mut self, eighths: u64) -> u32 {
        let total = self.carry + eighths;
        self.carry = total % EIGHTHS_PER_RED;
        u32::try_from(total / EIGHTHS_PER_RED).unwrap_or(u32::MAX)
    }

    /// Searches a slice's worth of the subject; `true` when the search is done.
    fn search(&mut self, subj: &[u8], budget: u32) -> (bool, u32) {
        let single = self.pats.len() == 1;
        let longest = self.pats.iter().map(Vec::len).max().unwrap_or(1);
        let mut eighths_left = u64::from(budget) * EIGHTHS_PER_RED;
        let mut spent = 0u64;
        let once = matches!(self.kind, SearchKind::Split { global: false, .. });
        loop {
            // The bytes this slice may still pass.
            let bytes = if single {
                eighths_left
            } else {
                eighths_left * 5 / 8
            } as usize;
            let limit = self.cursor.saturating_add(bytes.max(1)).min(self.end);
            let window_end = limit.saturating_add(longest - 1).min(self.end);
            match find(subj, self.cursor, limit, window_end, &self.pats) {
                Some((pos, len)) => {
                    // OTP's memchr finds the needle's last byte, billing a
                    // unit for each whole 8 bytes before it, then one unit
                    // to verify the alignment.
                    let cost = if single {
                        8 * ((pos + len - 1 - self.cursor) as u64 / 8) + 8
                    } else {
                        (pos + len - self.cursor) as u64 * 8 / 5
                    };
                    spent += cost;
                    eighths_left = eighths_left.saturating_sub(cost);
                    self.found.push((pos, len));
                    self.cursor = pos + len;
                    if once || self.cursor >= self.end {
                        return (true, self.bill(spent));
                    }
                }
                None => {
                    let passed = (limit - self.cursor) as u64;
                    spent += if single {
                        8 * (passed / 8)
                    } else {
                        passed * 8 / 5
                    };
                    self.cursor = limit;
                    if limit >= self.end {
                        return (true, self.bill(spent));
                    }
                    return (false, self.bill(spent));
                }
            }
            if eighths_left == 0 {
                return (false, self.bill(spent));
            }
        }
    }

    /// The parts or matches to build, in subject order.
    fn results(&self, subject_len: usize) -> Vec<(usize, usize)> {
        let SearchKind::Split { trim, trim_all, .. } = self.kind else {
            return self.found.clone();
        };
        let mut parts = Vec::with_capacity(self.found.len() + 1);
        let mut start = 0;
        for &(pos, len) in &self.found {
            parts.push((start, pos - start));
            start = pos + len;
        }
        parts.push((start, subject_len - start));
        if trim_all {
            parts.retain(|&(_, len)| len > 0);
        } else if trim {
            while parts.last().is_some_and(|&(_, len)| len == 0) {
                parts.pop();
            }
        }
        parts
    }
}

impl CoreYieldingBif for BinarySearch {
    fn step(
        &mut self,
        ctx: &mut BifCtx<'_>,
        _atoms: &AtomTable,
        _resources: &mut ColdResourceTable,
        roots: &mut ProcWordVec,
        reductions_budget: u32,
    ) -> CoreYieldStep {
        self.run(ctx, roots, reductions_budget)
    }

    fn trap_mfa(&self) -> Option<crate::compat_v1_shim::TrapMfa> {
        Some(("erlang", "binary_find_trap", 3))
    }
}

impl BinarySearch {
    /// One slice of the search or the build.
    fn run(
        &mut self,
        ctx: &mut BifCtx<'_>,
        roots: &mut ProcWordVec,
        reductions_budget: u32,
    ) -> CoreYieldStep {
        let subject = roots[SUBJECT];
        if self.searching {
            let r = read(&ctx.heap);
            let Some(view) = read_binary(&r, r.brand(subject)) else {
                return CoreYieldStep::Failed {
                    err: BifErr::BadArg,
                    culprit: RawWord::nil(),
                    reductions: 1,
                };
            };
            let subj = view.as_slice();
            let len = subj.len();
            let (done, reductions) = self.search(subj, reductions_budget);
            if !done {
                return CoreYieldStep::BudgetExhausted { reductions };
            }
            self.searching = false;
            self.pending = self.results(len);
            return CoreYieldStep::Yielded { reductions };
        }
        let mut acc = roots[ACC];
        let parts = (u64::from(reductions_budget) * PARTS_PER_RED) as usize;
        let mut built = 0;
        while built < parts {
            let Some((off, len)) = self.pending.pop() else {
                break;
            };
            let item = match self.kind {
                SearchKind::Matches => ctx
                    .heap
                    .alloc_tuple2(RawWord::small(off as i64), RawWord::small(len as i64)),
                SearchKind::Split { .. } => {
                    match extract_otp_bitstring_raw(&mut ctx.heap, subject, off * 8, len * 8) {
                        Ok(part) => part,
                        Err(_) => {
                            return CoreYieldStep::Failed {
                                err: BifErr::BadArg,
                                culprit: RawWord::nil(),
                                reductions: 1,
                            };
                        }
                    }
                }
            };
            acc = ctx.heap.alloc_cons(item, acc);
            built += 1;
        }
        roots[ACC] = acc;
        let reductions = u32::try_from((built as u64).div_ceil(PARTS_PER_RED)).unwrap_or(1);
        if self.pending.is_empty() {
            CoreYieldStep::Complete {
                result: acc,
                reductions,
            }
        } else {
            CoreYieldStep::BudgetExhausted { reductions }
        }
    }
}
