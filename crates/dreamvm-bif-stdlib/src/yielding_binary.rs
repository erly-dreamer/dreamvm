//! Cooperative chunked `binary:split/2,3` and `binary:matches/2,3` over large
//! subjects using SIMD `memchr::memmem` search.
//!
//! Subjects up to `64 KiB` run inline; larger subjects yield across turns and
//! report their real public BIF MFA.

use dreamvm_core_heap::binary::{
    BinView, extract_otp_bitstring_raw, read_binary_any_offset_in_heap,
};
use dreamvm_core_heap::cold_resources::ColdResourceTable;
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
    /// For a build: the subject's length, which ends the last split part.
    subject_len: usize,
    /// For a build: how many parts or matches are still to be considered, counted down from
    /// the last, which is consed first.
    remaining: usize,
    /// For a `trim` split build: whether the parts passed so far are all empty trailing ones.
    trimming: bool,
    /// A subject the aligned view cannot borrow, held as owned bytes across
    /// slices so a long search stays linear in the subject size.
    subject_bytes: Option<Vec<u8>>,
}

const SUBJECT: usize = 0;
const ACC: usize = 1;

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
            subject_len: 0,
            remaining: 0,
            trimming: false,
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

    /// The `(offset, length)` of split part `index`: between the end of match `index - 1` and
    /// the start of match `index`, or the subject's end for the last part.
    fn split_part(&self, index: usize) -> (usize, usize) {
        let start = index
            .checked_sub(1)
            .map_or(0, |prev| self.found[prev].0 + self.found[prev].1);
        let end = self.found.get(index).map_or(self.subject_len, |m| m.0);
        (start, end - start)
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
            let view = match self.subject_bytes.take() {
                Some(b) => Some(BinView::Owned(b)),
                // A whole-byte window shifted inside its parent (a binary
                // extracted after a non-byte-aligned prefix) is a valid subject.
                None => read_binary_any_offset_in_heap(&ctx.heap, subject),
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
            // A long subject that had to be copied stays owned by the search
            // while it continues, so the remaining slices do not recopy it.
            if let (false, BinView::Owned(b)) = (done, view) {
                self.subject_bytes = Some(b);
            }
            if !done {
                return CoreYieldStep::BudgetExhausted {
                    reductions: reductions_budget,
                };
            }
            self.searching = false;
            self.subject_len = len;
            match self.kind {
                SearchKind::Matches => self.remaining = self.found.len(),
                SearchKind::Split { trim, trim_all, .. } => {
                    self.remaining = self.found.len() + 1;
                    self.trimming = trim && !trim_all;
                }
            }
            return CoreYieldStep::Yielded { reductions };
        }
        let mut acc = roots[ACC];
        let parts = (reductions_budget.max(1) as usize).saturating_mul(PARTS_PER_RED);
        let mut considered = 0;
        while considered < parts && self.remaining > 0 {
            considered += 1;
            self.remaining -= 1;
            let item = match self.kind {
                SearchKind::Matches => {
                    let (pos, len) = self.found.pop().unwrap_or_default();
                    ctx.heap
                        .alloc_tuple2(RawWord::small(pos as i64), RawWord::small(len as i64))
                }
                SearchKind::Split { trim_all, .. } => {
                    let (off, len) = self.split_part(self.remaining);
                    // The match after this part is not needed again.
                    self.found.truncate(self.remaining);
                    if len == 0 && (trim_all || self.trimming) {
                        continue;
                    }
                    self.trimming = false;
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
        }
        // Give back the consumed matches once they are most of what the list holds.
        if self.found.capacity() > 2 * self.found.len() + 1024 {
            self.found.shrink_to(self.found.len());
        }
        roots[ACC] = acc;
        let reductions = u32::try_from(considered >> PARTS_PER_RED_SHIFT).unwrap_or(u32::MAX);
        if self.remaining == 0 {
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

#[cfg(test)]
mod tests {
    use super::*;
    use dreamvm_core_bif::RegionOwnerBifExt;
    use dreamvm_core_heap::RegionOwner;
    use dreamvm_core_heap::binary::{alloc_binary_raw, read_binary_any_offset_in_heap};
    use dreamvm_core_word::TAG_CONS;

    struct Outcome {
        /// The byte size of each part, or `(pos, len)` packed as `pos * 1000 + len`.
        sizes: Vec<usize>,
        /// Words consed by the slice that finished the search.
        built_by_search_slice: usize,
        /// The most words one later slice consed.
        widest_build: usize,
    }

    /// Searches `subject` for `pat`, a one-reduction budget per slice, and reads the result.
    fn drive(subject: &[u8], pat: &[u8], kind: SearchKind) -> Outcome {
        let mut owner = RegionOwner::with_capacity(1 << 22, 0);
        let mut outcome = None;
        owner
            .with_bif_ctx(|ctx| {
                let bin = alloc_binary_raw(&mut ctx.heap, subject);
                let mut search = BinarySearch {
                    pats: vec![pat.to_vec()],
                    kind,
                    cursor: 0,
                    end: subject.len(),
                    found: Vec::new(),
                    searching: true,
                    subject_len: 0,
                    remaining: 0,
                    trimming: false,
                    subject_bytes: None,
                };
                let mut roots = ProcWordVec::with_capacity_in(2, OriginAlloc::new());
                roots.push(bin);
                roots.push(RawWord::nil());
                let (mut built_by_search_slice, mut widest_build) = (0, 0);
                let result = loop {
                    let before = ctx.heap.young_top;
                    let was_searching = search.searching;
                    let step = search.run(ctx, &mut roots, 1);
                    let consed = ctx.heap.young_top - before;
                    if was_searching {
                        if !search.searching {
                            built_by_search_slice = consed;
                        }
                    } else {
                        widest_build = widest_build.max(consed);
                    }
                    if let CoreYieldStep::Complete { result, .. } = step {
                        break result;
                    }
                };
                let mut sizes = Vec::new();
                let mut list = result;
                while let Some(&[head, tail]) = ctx
                    .heap
                    .object_tail(list, TAG_CONS)
                    .and_then(|cell| cell.get(..2))
                {
                    sizes.push(match kind {
                        SearchKind::Matches => {
                            let pair = ctx.heap.object_tail(head, dreamvm_core_word::TAG_TUPLE);
                            let pair = pair.expect("a {Pos, Len} tuple");
                            pair[1].as_small().unwrap() as usize * 1000
                                + pair[2].as_small().unwrap() as usize
                        }
                        SearchKind::Split { .. } => read_binary_any_offset_in_heap(&ctx.heap, head)
                            .expect("a binary part")
                            .as_slice()
                            .len(),
                    });
                    list = tail;
                }
                outcome = Some(Outcome {
                    sizes,
                    built_by_search_slice,
                    widest_build,
                });
            })
            .unwrap();
        outcome.unwrap()
    }

    fn split(global: bool, trim: bool, trim_all: bool) -> SearchKind {
        SearchKind::Split {
            global,
            trim,
            trim_all,
        }
    }

    /// Each expectation is the part sizes of pinned OTP's `binary:split/3`.
    #[test]
    fn split_projection_keeps_otp_part_lists() {
        let sizes = |subject: &[u8], kind| drive(subject, b",", kind).sizes;
        let subject = b",a,,bb,,";
        assert_eq!(
            sizes(subject, split(true, false, false)),
            [0, 1, 0, 2, 0, 0]
        );
        assert_eq!(sizes(subject, split(true, true, false)), [0, 1, 0, 2]);
        assert_eq!(sizes(subject, split(true, false, true)), [1, 2]);
        assert_eq!(sizes(subject, split(true, true, true)), [1, 2]);
        assert_eq!(sizes(subject, split(false, false, false)), [0, 7]);
        assert_eq!(sizes(b",,,", split(true, true, false)), [] as [usize; 0]);
        assert_eq!(sizes(b"abc", split(true, false, false)), [3]);
    }

    #[test]
    fn matches_projection_lists_positions_in_subject_order() {
        assert_eq!(
            drive(b"a.b.c", b".", SearchKind::Matches).sizes,
            [1_001, 3_001]
        );
    }

    /// Projecting a result of any size is paid for in slices: the slice that ends the search
    /// builds nothing, and each later slice builds no more than its parts budget.
    #[test]
    fn projection_of_many_matches_is_budgeted_per_slice() {
        let subject = vec![b'a'; 100_000];
        for (kind, parts) in [
            (SearchKind::Matches, 100_000),
            (split(true, false, false), 100_001),
        ] {
            let outcome = drive(&subject, b"a", kind);
            assert_eq!(outcome.sizes.len(), parts);
            assert_eq!(outcome.built_by_search_slice, 0);
            // A reduction builds `PARTS_PER_RED` parts: a cons (2 words) and a tuple or
            // sub-binary (3 words) each.
            assert!(
                outcome.widest_build <= PARTS_PER_RED * 5,
                "{}",
                outcome.widest_build
            );
        }
    }
}
