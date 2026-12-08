//! Cooperative chunked `binary:split/2,3` and `binary:matches/2,3` over large
//! subjects using SIMD `memchr::memmem` search.
//!
//! Subjects up to `64 KiB` run inline; larger subjects yield across turns and
//! report their real public BIF MFA.

use dreamvm_core_heap::binary::{
    BinView, KeptBytes, extract_otp_bitstring_raw, keep_long_window_in_heap,
    read_binary_any_offset_in_heap,
};
use dreamvm_core_heap::cold_resources::ColdResourceTable;
use dreamvm_core_heap::{OriginAlloc, ProcWordVec, Processes};
use dreamvm_core_word::{AtomTable, RawWord};

use dreamvm_core_bif::yielding::{CoreYieldStep, CoreYieldingBif, yield_core_bif};
use dreamvm_core_bif::{BIF_RAW, BifCtx, BifErr, BifRet};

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

/// Entries of one [`Matches`] chunk (`64 KiB`): the most any one slice allocates, moves or
/// releases of the match table.
const MATCH_CHUNK: usize = 4096;

type MatchChunk = Vec<(usize, usize), OriginAlloc<Processes>>;

/// The `(start, length)` of each match found so far, in subject order, in the process's own
/// storage. The table is a list of fixed-size chunks: growing it never relocates what it
/// holds, and the build, which consumes matches from the last, frees each chunk as it empties.
/// Only the directory of chunks grows by relocation: 24 bytes per 4096 matches, under 0.6% of
/// the table, and every growth is fallible.
struct Matches {
    chunks: Vec<MatchChunk, OriginAlloc<Processes>>,
    len: usize,
}

impl Matches {
    fn new() -> Self {
        Self {
            chunks: Vec::new_in(OriginAlloc::new()),
            len: 0,
        }
    }

    fn len(&self) -> usize {
        self.len
    }

    /// Appends a match, or reports that the process may not have room for it.
    fn push(&mut self, found: (usize, usize)) -> Result<(), BifErr> {
        if self
            .chunks
            .last()
            .is_none_or(|chunk| chunk.len() == MATCH_CHUNK)
        {
            self.chunks
                .try_reserve(1)
                .map_err(|_| BifErr::SystemLimit)?;
            self.chunks.push(Vec::new_in(OriginAlloc::new()));
        }
        let Some(chunk) = self.chunks.last_mut() else {
            return Err(BifErr::SystemLimit);
        };
        // A chunk grows by doubling up to `MATCH_CHUNK`, so a short table stays small.
        chunk.try_reserve(1).map_err(|_| BifErr::SystemLimit)?;
        chunk.push(found);
        self.len += 1;
        Ok(())
    }

    /// Match `index`; every chunk but the last is full, so it is found by arithmetic.
    fn get(&self, index: usize) -> Option<(usize, usize)> {
        self.chunks
            .get(index / MATCH_CHUNK)?
            .get(index % MATCH_CHUNK)
            .copied()
    }

    /// Removes and returns the last match, freeing its chunk when that was the chunk's last.
    fn pop(&mut self) -> Option<(usize, usize)> {
        let chunk = self.chunks.last_mut()?;
        let found = chunk.pop();
        if chunk.is_empty() {
            self.chunks.pop();
        }
        self.len -= usize::from(found.is_some());
        found
    }

    /// Drops the matches from `len` on.
    fn truncate(&mut self, len: usize) {
        while self.len > len {
            self.pop();
        }
    }
}

/// A subject copied out of its parent, which a long search keeps across slices.
type SubjectCopy = KeptBytes;

/// The subject a slice searches: borrowed from the heap, or the copy the search keeps.
enum Subject<'a> {
    Heap(BinView<'a>),
    Copy(SubjectCopy),
}

/// A binary search and result build in slices.
pub struct BinarySearch {
    pats: Vec<Vec<u8>>,
    kind: SearchKind,
    cursor: usize,
    end: usize,
    found: Matches,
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
    subject_bytes: Option<SubjectCopy>,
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
            found: Matches::new(),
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
                            BIF_RAW, result,
                        ));
                    }
                    CoreYieldStep::Yielded { reductions: r }
                    | CoreYieldStep::BudgetExhausted { reductions: r } => {
                        reductions = reductions.saturating_add(r);
                    }
                    CoreYieldStep::Failed { err, .. } => return BifRet::err(err),
                    _ => return BifRet::err(BifErr::BadArg),
                }
            }
        }
        yield_core_bif(Box::new(search), roots)
    }

    /// Searches a slice's worth of the subject; `(done, reductions)`.
    fn search(&mut self, subj: &[u8], budget: u32) -> Result<(bool, u32), BifErr> {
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
                        self.found.push((pos, p.len()))?;
                        self.cursor = pos + p.len();
                        if once || self.cursor >= self.end {
                            let scanned = self.cursor.saturating_sub(start_cursor);
                            return Ok((
                                true,
                                u32::try_from(scanned >> BYTES_PER_RED_SHIFT).unwrap_or(u32::MAX),
                            ));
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
            return Ok((self.cursor >= self.end, reds));
        }

        while self.cursor < limit {
            match find(subj, self.cursor, limit, window_end, &self.pats) {
                Some((pos, len)) => {
                    self.found.push((pos, len))?;
                    self.cursor = pos + len;
                    if once || self.cursor >= self.end {
                        let scanned = self.cursor.saturating_sub(start_cursor);
                        return Ok((
                            true,
                            u32::try_from(scanned >> BYTES_PER_RED_SHIFT).unwrap_or(u32::MAX),
                        ));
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
        Ok((self.cursor >= self.end, reds))
    }

    /// The `(offset, length)` of split part `index`: between the end of match `index - 1` and
    /// the start of match `index`, or the subject's end for the last part.
    fn split_part(&self, index: usize) -> (usize, usize) {
        let start = index
            .checked_sub(1)
            .and_then(|prev| self.found.get(prev))
            .map_or(0, |(pos, len)| pos + len);
        let end = self.found.get(index).map_or(self.subject_len, |m| m.0);
        (start, end.saturating_sub(start))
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
            let fail = |err| CoreYieldStep::Failed {
                err,
                culprit: RawWord::nil(),
                reductions: 1,
            };
            let subject_view = match self.subject_bytes.take() {
                Some(copy) => Subject::Copy(copy),
                // A whole-byte window shifted inside its parent (a binary extracted after a
                // non-byte-aligned prefix) is a valid subject. A long shifted window, or a
                // long one inside a packed literal, is copied once into storage the process
                // owns, which the search keeps across slices.
                None => match keep_long_window_in_heap(&ctx.heap, subject) {
                    Err(err) => return fail(BifErr::from_heap_err(err)),
                    Ok(Some(copy)) => Subject::Copy(copy),
                    Ok(None) => match read_binary_any_offset_in_heap(&ctx.heap, subject) {
                        None => return fail(BifErr::BadArg),
                        Some(view) => Subject::Heap(view),
                    },
                },
            };
            let subj = match &subject_view {
                Subject::Heap(view) => view.as_slice(),
                Subject::Copy(copy) => copy.as_slice(),
            };
            let len = subj.len();
            let (done, reductions) = match self.search(subj, reductions_budget) {
                Ok(slice) => slice,
                Err(err) => return fail(err),
            };
            // A long subject that had to be copied stays owned by the search
            // while it continues, so the remaining slices do not recopy it.
            if let (false, Subject::Copy(copy)) = (done, subject_view) {
                self.subject_bytes = Some(copy);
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
        drive_with(|heap| alloc_binary_raw(heap, subject), pat, kind, false)
    }

    /// `drive` over the subject `make_subject` builds, collecting garbage between slices when
    /// `collect` is set, so the search and the build must keep every term they hold rooted.
    fn drive_with(
        make_subject: impl FnOnce(&mut dreamvm_core_heap::region::HeapMut<'_>) -> RawWord,
        pat: &[u8],
        kind: SearchKind,
        collect: bool,
    ) -> Outcome {
        let mut owner = RegionOwner::with_capacity(1 << 22, 0);
        let ((bin, end), _) = owner
            .with_bif_ctx(|ctx| {
                let bin = make_subject(&mut ctx.heap);
                let end = read_binary_any_offset_in_heap(&ctx.heap, bin)
                    .expect("a binary subject")
                    .as_slice()
                    .len();
                (bin, end)
            })
            .unwrap();
        let mut search = BinarySearch {
            pats: vec![pat.to_vec()],
            kind,
            cursor: 0,
            end,
            found: Matches::new(),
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
            let was_searching = search.searching;
            let ((step, consed), _) = owner
                .with_bif_ctx(|ctx| {
                    let before = ctx.heap.young_top;
                    let step = search.run(ctx, &mut roots, 1);
                    (step, ctx.heap.young_top - before)
                })
                .unwrap();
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
            if collect {
                owner.collect_full(&mut roots, None, false);
            }
        };
        let (sizes, _) = owner
            .with_bif_ctx(|ctx| {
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
                sizes
            })
            .unwrap();
        Outcome {
            sizes,
            built_by_search_slice,
            widest_build,
        }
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

    /// A `trim` split drops trailing empty parts across as many build slices as they take, and
    /// the parts before them survive, with garbage collected between every slice.
    #[test]
    fn trim_boundary_crosses_build_slices_across_collections() {
        let mut subject = b"a,b".to_vec();
        subject.extend(std::iter::repeat_n(b',', 10 * PARTS_PER_RED));
        for (kind, expected) in [
            (split(true, true, false), vec![1, 1]),
            (split(true, true, true), vec![1, 1]),
            (split(true, false, true), vec![1, 1]),
        ] {
            let outcome = drive_with(|heap| alloc_binary_raw(heap, &subject), b",", kind, true);
            assert_eq!(outcome.sizes, expected);
        }
        // Without `trim` the empty parts stay: `a`, `b` and `10 * PARTS_PER_RED` empties.
        let kept = drive_with(
            |heap| alloc_binary_raw(heap, &subject),
            b",",
            split(true, false, false),
            true,
        );
        assert_eq!(kept.sizes.len(), 10 * PARTS_PER_RED + 2);
    }

    /// A packed heap binary above 64 bytes in the young heap, the shape of a BEAM literal.
    fn packed_heap_bin(heap: &mut dreamvm_core_heap::region::HeapMut<'_>, bytes: &[u8]) -> RawWord {
        let top = heap.young_top;
        let words = bytes.len().div_ceil(8);
        heap.young[top] = RawWord::heap_bin_header(bytes.len());
        dreamvm_core_heap::region::pack_bytes_le_into_slice(
            &mut heap.young[top + 1..top + 1 + words],
            bytes,
        );
        heap.young_top = top + 1 + words;
        RawWord::direct(
            dreamvm_core_word::TAG_BOXED,
            dreamvm_core_word::SPACE_YOUNG,
            top,
        )
    }

    /// A long packed literal subject, aligned or starting mid-byte, is copied once and kept
    /// across the one-reduction slices, so the search is linear in the subject.
    #[test]
    fn packed_literal_subject_is_searched_across_slices() {
        let text: Vec<u8> = b"ab,".repeat(10_000);
        let mut parent = vec![text[0] >> 3];
        parent.extend(text.windows(2).map(|w| (w[0] << 5) | (w[1] >> 3)));
        parent.push(text[text.len() - 1] << 5);
        for shifted in [false, true] {
            let make = |heap: &mut dreamvm_core_heap::region::HeapMut<'_>| {
                if !shifted {
                    return packed_heap_bin(heap, &text);
                }
                let bin = packed_heap_bin(heap, &parent);
                extract_otp_bitstring_raw(heap, bin, 3, text.len() * 8).expect("a shifted window")
            };
            let parts = drive_with(make, b",", split(true, false, false), false);
            assert_eq!(parts.sizes.len(), 10_001);
            assert!(parts.sizes[..10_000].iter().all(|&size| size == 2));
            let matches = drive_with(make, b",", SearchKind::Matches, false);
            assert_eq!(matches.sizes.len(), 10_000);
            assert_eq!(matches.sizes[9_999], 29_999 * 1000 + 1);
        }
    }

    /// A subject that starts mid-byte is copied once into the process's storage and searched
    /// from that copy across slices, with its parts cut from the shifted original after a
    /// collection has moved it.
    #[test]
    fn shifted_subject_is_searched_and_split_across_collections() {
        let text: Vec<u8> = b"ab,".repeat(30_000);
        // The same bytes `text` holds, three bits into a parent binary.
        let mut parent = vec![text[0] >> 3];
        parent.extend(text.windows(2).map(|w| (w[0] << 5) | (w[1] >> 3)));
        parent.push(text[text.len() - 1] << 5);
        let shifted = |heap: &mut dreamvm_core_heap::region::HeapMut<'_>| {
            let bin = alloc_binary_raw(heap, &parent);
            extract_otp_bitstring_raw(heap, bin, 3, text.len() * 8).expect("a shifted window")
        };
        let parts = drive_with(shifted, b",", split(true, false, false), true);
        assert_eq!(parts.sizes.len(), 30_001);
        assert!(parts.sizes[..30_000].iter().all(|&size| size == 2));
        let matches = drive_with(shifted, b",", SearchKind::Matches, true);
        assert_eq!(matches.sizes.len(), 30_000);
        assert_eq!(matches.sizes[0], 2_001);
        assert_eq!(matches.sizes[29_999], 89_999 * 1000 + 1);
    }

    /// The match table is chunked: it keeps subject order across chunks and frees a chunk as
    /// soon as the build has consumed it.
    #[test]
    fn match_table_pops_in_reverse_and_frees_emptied_chunks() {
        let mut matches = Matches::new();
        let total = 2 * MATCH_CHUNK + 5;
        for i in 0..total {
            matches.push((i, 1)).unwrap();
        }
        assert_eq!(matches.len(), total);
        assert_eq!(matches.chunks.len(), 3);
        assert_eq!(matches.get(MATCH_CHUNK + 1), Some((MATCH_CHUNK + 1, 1)));
        assert_eq!(matches.get(total), None);

        assert_eq!(matches.pop(), Some((total - 1, 1)));
        matches.truncate(2 * MATCH_CHUNK);
        assert_eq!(matches.chunks.len(), 2, "the emptied chunk is released");
        matches.truncate(0);
        assert_eq!(matches.len(), 0);
        assert!(matches.chunks.is_empty());
        assert_eq!(matches.pop(), None);
    }
}
