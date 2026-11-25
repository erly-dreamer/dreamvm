//! Cooperative chunked `binary:split/2,3` and `binary:matches/2,3` over large
//! subjects using SIMD `memchr::memmem` search.
//!
//! Subjects up to `64 KiB` run inline; larger subjects yield across turns and
//! report their real public BIF MFA.

use dreamvm_core_heap::binary::{
    BinView, extract_otp_bitstring_raw, read_binary, read_binary_bytes_any_offset,
};
use dreamvm_core_heap::cold_resources::ColdResourceTable;
use dreamvm_core_heap::region::{HeapMut, TurnRead};
use dreamvm_core_heap::{OriginAlloc, ProcWordVec};
use dreamvm_core_word::{AtomTable, RawWord};

use dreamvm_core_bif::yielding::{CoreYieldStep, CoreYieldingBif, yield_core_bif};
use dreamvm_core_bif::{BifCtx, BifErr, BifRet};

/// Search bytes scanned per reduction (`>> 8`).
const BYTES_PER_RED_SHIFT: u32 = 8;
const BYTES_PER_RED: usize = 1 << BYTES_PER_RED_SHIFT;
/// Result parts built per reduction (`>> 6`).
const PARTS_PER_RED_SHIFT: u32 = 6;
const PARTS_PER_RED: usize = 1 << PARTS_PER_RED_SHIFT;
/// Maximum search scope completed inline (`64 KiB`).
const INLINE_BYTES: usize = 65_536;

/// What the search produces.
#[derive(Clone, Copy)]
pub enum SearchKind {
    /// `binary:matches`: `{Pos, Len}` for each match.
    Matches,
    /// `binary:split`: the parts between matches.
    Split {
        /// Whether to split after every match rather than only the first.
        global: bool,
        /// Whether to drop trailing empty parts from the split result.
        trim: bool,
        /// Whether to drop all empty parts from the split result.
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
    searching: bool,
    /// For a build: the parts or matches still to cons, last first.
    pending: Vec<(usize, usize)>,
    /// A subject the aligned view cannot borrow, held as owned bytes across
    /// slices so a long search stays linear in the subject size.
    subject_bytes: Option<Vec<u8>>,
}

const SUBJECT: usize = 0;
const ACC: usize = 1;

fn read<'a, 'call>(heap: &'a HeapMut<'call>) -> TurnRead<'a, 'call> {
    TurnRead::new(
        [&heap.young[..heap.young_top], heap.old, heap.lit, &[]],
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
    if from >= start_limit {
        return None;
    }
    if let [p] = pats {
        if p.len() > end.saturating_sub(from) {
            return None;
        }
        let haystack_end = start_limit
            .saturating_sub(1)
            .saturating_add(p.len())
            .min(end);
        let haystack = subj.get(from..haystack_end)?;
        let rel = memchr::memmem::Finder::new(p).find(haystack)?;
        return Some((from + rel, p.len()));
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
    /// Searches `subject` for `pats` within `start..end`: inline when
    /// `end - start <= 64 KiB`, otherwise in slices across the caller's turns.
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
            searching: true,
            pending: Vec::new(),
            subject_bytes: None,
        };
        let mut roots = ProcWordVec::with_capacity_in(2, OriginAlloc::new());
        roots.push(subject);
        roots.push(RawWord::nil());
        if end - start <= INLINE_BYTES {
            let mut reductions = 0u32;
            loop {
                match search.run(ctx, &mut roots, u32::MAX / 512) {
                    CoreYieldStep::Complete {
                        result,
                        reductions: r,
                    } => {
                        let extra = reductions.saturating_add(r);
                        if extra > 0 {
                            ctx.charge_work(extra);
                        }
                        return BifRet::ok(dreamvm_core_bif::BifVal::from_raw_unchecked_call(
                            result,
                        ));
                    }
                    CoreYieldStep::Yielded { reductions: r }
                    | CoreYieldStep::BudgetExhausted { reductions: r } => {
                        reductions = reductions.saturating_add(r);
                    }
                    _ => return BifRet::err(BifErr::BadArg),
                }
            }
        }
        yield_core_bif(Box::new(search), roots)
    }

    /// Searches a slice's worth of the subject; `(done, reductions)`.
    fn search(&mut self, subj: &[u8], budget: u32) -> (bool, u32) {
        let longest = self.pats.iter().map(Vec::len).max().unwrap_or(1);
        let max_bytes = (budget.max(1) as usize).saturating_mul(BYTES_PER_RED);
        let start_cursor = self.cursor;
        let limit = self.cursor.saturating_add(max_bytes).min(self.end);
        let window_end = limit.saturating_add(longest - 1).min(self.end);
        let once = matches!(self.kind, SearchKind::Split { global: false, .. });

        if let [p] = self.pats.as_slice() {
            let finder = memchr::memmem::Finder::new(p);
            while self.cursor < limit {
                if p.len() > window_end.saturating_sub(self.cursor) {
                    self.cursor = limit;
                    break;
                }
                let haystack_end = limit
                    .saturating_sub(1)
                    .saturating_add(p.len())
                    .min(window_end);
                let Some(haystack) = subj.get(self.cursor..haystack_end) else {
                    self.cursor = limit;
                    break;
                };
                match finder.find(haystack) {
                    Some(rel) => {
                        let pos = self.cursor + rel;
                        self.found.push((pos, p.len()));
                        self.cursor = pos + p.len();
                        if once || self.cursor >= self.end {
                            let scanned = self.cursor.saturating_sub(start_cursor);
                            return (
                                true,
                                u32::try_from(scanned >> BYTES_PER_RED_SHIFT).unwrap_or(u32::MAX),
                            );
                        }
                    }
                    None => {
                        self.cursor = limit;
                        break;
                    }
                }
            }
            let scanned = self.cursor.saturating_sub(start_cursor);
            let reds = u32::try_from(scanned >> BYTES_PER_RED_SHIFT).unwrap_or(u32::MAX);
            return (self.cursor >= self.end, reds);
        }

        while self.cursor < limit {
            match find(subj, self.cursor, limit, window_end, &self.pats) {
                Some((pos, len)) => {
                    self.found.push((pos, len));
                    self.cursor = pos + len;
                    if once || self.cursor >= self.end {
                        let scanned = self.cursor.saturating_sub(start_cursor);
                        return (
                            true,
                            u32::try_from(scanned >> BYTES_PER_RED_SHIFT).unwrap_or(u32::MAX),
                        );
                    }
                }
                None => {
                    self.cursor = limit;
                    break;
                }
            }
        }
        let scanned = self.cursor.saturating_sub(start_cursor);
        let reds = u32::try_from(scanned >> BYTES_PER_RED_SHIFT).unwrap_or(u32::MAX);
        (self.cursor >= self.end, reds)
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
            let brand = r.brand(subject);
            let view = match self.subject_bytes.take() {
                Some(b) => Some(BinView::Owned(b)),
                None => {
                    // A whole-byte window shifted inside its parent (a binary
                    // extracted after a non-byte-aligned prefix) is a valid
                    // subject: realign it the way the setup reader admitted it.
                    read_binary(&r, brand)
                        .or_else(|| read_binary_bytes_any_offset(&r, brand).map(BinView::Owned))
                }
            };
            let Some(view) = view else {
                return CoreYieldStep::Failed {
                    err: BifErr::BadArg,
                    culprit: RawWord::nil(),
                    reductions: 1,
                };
            };
            let subj = view.as_slice();
            let len = subj.len();
            let (done, reductions) = self.search(subj, reductions_budget);
            // A subject the aligned view cannot borrow stays owned by the
            // search while it continues, so the remaining slices do not recopy it.
            if let (false, BinView::Owned(b)) = (done, view) {
                self.subject_bytes = Some(b);
            }
            if !done {
                return CoreYieldStep::BudgetExhausted {
                    reductions: reductions_budget,
                };
            }
            self.searching = false;
            self.pending = self.results(len);
            return CoreYieldStep::Yielded { reductions };
        }
        let mut acc = roots[ACC];
        let parts = (reductions_budget.max(1) as usize).saturating_mul(PARTS_PER_RED);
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
        let reductions = u32::try_from(built >> PARTS_PER_RED_SHIFT).unwrap_or(u32::MAX);
        if self.pending.is_empty() {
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
