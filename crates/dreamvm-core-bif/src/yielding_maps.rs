//! Map BIFs over large inputs that build their result in bounded slices, as
//! OTP's trapping `maps:from_list/1`, `maps:from_keys/2`, `maps:merge/2`,
//! `maps:keys/1` and `maps:values/1` do.
//!
//! Each continuation keeps the heap words it needs between slices in its
//! `roots`, which the runtime traces and updates across collections, and bills
//! its work in reductions measured against the pinned OTP.

use dreamvm_core_heap::cold_resources::ColdResourceTable;
use dreamvm_core_heap::flatmap::{MAX_FLATMAP_ARITY, alloc_flatmap_pairs_raw};
use dreamvm_core_heap::hamt::{HamtWalk, alloc_hamt_from_pairs, map_put_raw};
use dreamvm_core_heap::hamt_build::HamtBulk;
use dreamvm_core_heap::hamt_merge::{HamtMerge, MAP_MERGE_ITERATIONS_PER_RED, MergeSlice};
use dreamvm_core_heap::region::HeapMut;
use dreamvm_core_heap::{OriginAlloc, ProcWordVec};
use dreamvm_core_word::{
    AtomTable, HDR_HAMT_NODE, HDR_SUBTAG_MASK, HDR_TUPLE, RawWord, TAG_BOXED, TAG_CONS, TAG_TUPLE,
};

use crate::compat_v1_shim::{CoreYieldStep, CoreYieldingBif, yield_core_bif};
use crate::{BifCtx, BifErr, BifRet};

/// Whether `list` has more cells than a flatmap has keys, so building a map
/// from it continues in slices.
#[must_use]
pub fn list_builds_in_slices(heap: &HeapMut<'_>, mut list: RawWord) -> bool {
    for _ in 0..=MAX_FLATMAP_ARITY {
        match heap
            .object_tail(list, TAG_CONS)
            .and_then(|cell| cell.get(1))
        {
            Some(&tail) => list = tail,
            None => return false,
        }
    }
    true
}

/// Whether `map` is a hash trie rather than a flatmap.
#[must_use]
pub fn is_hamt(heap: &HeapMut<'_>, map: RawWord) -> bool {
    map_subtag(heap, map) == Some(HDR_HAMT_NODE)
}

fn map_subtag(heap: &HeapMut<'_>, map: RawWord) -> Option<u64> {
    let hdr = heap.object_tail(map, TAG_BOXED)?.first()?;
    Some(hdr.0 & HDR_SUBTAG_MASK)
}

/// Work is counted in OTP's trap-driver iterations, so many per reduction.
/// `maps:from_list/1` and `maps:from_keys/2` run 40 a reduction, `maps:keys/1`
/// and `maps:values/1` 15 (`erl_map.c`).
const FROM_LIST_ITERATIONS_PER_RED: u64 = 40;
const MAP_LIST_ITERATIONS_PER_RED: u64 = 15;

/// Iterations one association costs `maps:from_list/1` or `maps:from_keys/2`
/// over `n` of them, in tenths. OTP validates the list, hashes each pair,
/// sorts them by hash with a quicksort whose pivots follow addresses, and
/// builds the trie, so its figure varies a few percent from run to run. Its
/// mean is about twelve iterations a pair plus a random-pivot quicksort's
/// `2 ln 2 * log2(n)` comparisons a pair, which this follows within two
/// percent from 300 to 100,000 pairs.
fn from_list_tenths_per_pair(n: u64) -> u64 {
    let log2 = (n.max(2) as f64).log2();
    123 + (20.0 * core::f64::consts::LN_2 * log2).round() as u64
}

/// Reductions for `used` iterations, at least one.
fn reductions(used: u64, per_red: u64) -> u32 {
    u32::try_from(used.div_ceil(per_red).max(1)).unwrap_or(u32::MAX)
}

/// What a slice of list walking or map building ran into.
enum Walk {
    /// The input is exhausted.
    Done,
    /// The slice's budget ran out first.
    Exhausted,
    /// The input is not what the BIF accepts.
    Bad,
}

/// `maps:from_list/1` or `maps:from_keys/2` over a long list.
///
/// Its roots are the list cursor, the list, the value for `from_keys`, then
/// the pairs collected and the subtrees built so far. As OTP does, it first
/// walks the list to check it and count its elements, then collects each
/// distinct key once, a later pair's value replacing an earlier one's, and
/// builds the map in bulk: a flatmap when at most 32 keys are distinct,
/// otherwise the canonical trie, bottom up in slices. Both BIFs share OTP's
/// hashmap build (`hashmap_from_validated_list`), so they bill alike.
pub struct FromList {
    phase: FromListPhase,
    /// `from_keys`: every key maps to `roots[VALUE]`.
    keys_only: bool,
    bulk: HamtBulk,
    /// Iterations spent so far, in tenths, and the reductions billed for
    /// them; OTP bills its iterations once, rounded down.
    spent_tenths: u64,
    billed: u64,
}

enum FromListPhase {
    /// `walked` cells checked so far.
    Check { walked: u64 },
    /// Collecting pairs; each costs `tenths` tenths of an iteration here and
    /// as much again when its leaf is built.
    Collect { tenths: u64 },
    /// Building the trie.
    Build { tenths: u64, billed_leaves: u64 },
}

const CURSOR: usize = 0;
const LIST_HEAD: usize = 1;
const VALUE: usize = 2;
const PAIRS: usize = 3;

impl FromList {
    /// Continues `maps:from_list(List)` in slices.
    pub fn start<'call>(list: RawWord) -> BifRet<'call> {
        Self::begin(false, list, RawWord::nil())
    }

    /// Continues `maps:from_keys(Keys, Value)` in slices.
    pub fn start_keys<'call>(keys: RawWord, value: RawWord) -> BifRet<'call> {
        Self::begin(true, keys, value)
    }

    fn begin<'call>(keys_only: bool, list: RawWord, value: RawWord) -> BifRet<'call> {
        yield_core_bif(
            Box::new(Self {
                phase: FromListPhase::Check { walked: 0 },
                keys_only,
                bulk: HamtBulk::new(),
                spent_tenths: 0,
                billed: 0,
            }),
            proc_words(&[list, list, value]),
        )
    }

    /// The reductions for `tenths` more tenths of an iteration.
    fn bill(&mut self, tenths: u64) -> u32 {
        self.spent_tenths += tenths;
        let total = self.spent_tenths / (10 * FROM_LIST_ITERATIONS_PER_RED);
        let reductions = total - self.billed;
        self.billed = total;
        u32::try_from(reductions).unwrap_or(u32::MAX)
    }

    /// The association element `w` stands for, if it is one.
    fn association(
        &self,
        heap: &HeapMut<'_>,
        value: RawWord,
        w: RawWord,
    ) -> Option<(RawWord, RawWord)> {
        if self.keys_only {
            Some((w, value))
        } else {
            pair_of(heap, w)
        }
    }
}

/// The two words of `{K, V}`, if `w` is a 2-tuple.
fn pair_of(heap: &HeapMut<'_>, w: RawWord) -> Option<(RawWord, RawWord)> {
    let tuple = heap.object_tail(w, TAG_TUPLE)?;
    let hdr = tuple.first()?.0;
    if (hdr & HDR_SUBTAG_MASK) != HDR_TUPLE || RawWord::header_payload(hdr) != 2 {
        return None;
    }
    Some((*tuple.get(1)?, *tuple.get(2)?))
}

/// Walks up to `cells` cells of the list at `roots[CURSOR]`, handing each
/// element to `visit`; an element `visit` refuses or an improper tail is bad.
fn walk_list(
    heap: &mut HeapMut<'_>,
    roots: &mut ProcWordVec,
    cells: u64,
    walked: &mut u64,
    mut visit: impl FnMut(&mut HeapMut<'_>, &mut ProcWordVec, RawWord) -> bool,
) -> Walk {
    let mut left = cells;
    loop {
        let cursor = roots[CURSOR];
        if cursor.is_nil() {
            return Walk::Done;
        }
        if left == 0 {
            return Walk::Exhausted;
        }
        let Some(&[head, tail]) = heap.object_tail(cursor, TAG_CONS).and_then(|c| c.get(..2))
        else {
            return Walk::Bad;
        };
        if !visit(heap, roots, head) {
            return Walk::Bad;
        }
        roots[CURSOR] = tail;
        left -= 1;
        *walked += 1;
    }
}

impl CoreYieldingBif for FromList {
    fn step(
        &mut self,
        ctx: &mut BifCtx<'_>,
        _atoms: &AtomTable,
        _resources: &mut ColdResourceTable,
        roots: &mut ProcWordVec,
        reductions_budget: u32,
    ) -> CoreYieldStep {
        let budget = u64::from(reductions_budget) * FROM_LIST_ITERATIONS_PER_RED;
        match self.phase {
            FromListPhase::Check { mut walked } => {
                let before = walked;
                let keys_only = self.keys_only;
                let walk = walk_list(&mut ctx.heap, roots, budget, &mut walked, |heap, _, w| {
                    keys_only || pair_of(heap, w).is_some()
                });
                let reductions = self.bill((walked - before) * 10);
                self.phase = FromListPhase::Check { walked };
                match walk {
                    Walk::Exhausted => CoreYieldStep::BudgetExhausted { reductions },
                    Walk::Bad => bad_arg(reductions),
                    Walk::Done => {
                        // The check bills one iteration a pair of the total;
                        // collecting and building share the rest.
                        let tenths = from_list_tenths_per_pair(walked).saturating_sub(10) / 2;
                        roots[CURSOR] = roots[LIST_HEAD];
                        self.phase = FromListPhase::Collect { tenths };
                        CoreYieldStep::Yielded { reductions }
                    }
                }
            }
            FromListPhase::Collect { tenths } => {
                let pairs = (budget * 10 / tenths.max(1)).max(1);
                let mut taken = 0;
                let value = roots[VALUE];
                let mut cursor = roots[CURSOR];
                let mut failed = false;
                while taken < pairs && !cursor.is_nil() {
                    let Some(&[head, tail]) = ctx
                        .heap
                        .object_tail(cursor, TAG_CONS)
                        .and_then(|c| c.get(..2))
                    else {
                        failed = true;
                        break;
                    };
                    let Some((k, v)) = self.association(&ctx.heap, value, head) else {
                        failed = true;
                        break;
                    };
                    if self.bulk.add(&ctx.heap, roots, PAIRS, k, v).is_err() {
                        failed = true;
                        break;
                    }
                    cursor = tail;
                    taken += 1;
                }
                roots[CURSOR] = cursor;
                let reductions = self.bill(taken * tenths);
                if failed {
                    return bad_arg(reductions);
                }
                if !cursor.is_nil() {
                    return CoreYieldStep::BudgetExhausted { reductions };
                }
                if self.bulk.len() <= MAX_FLATMAP_ARITY {
                    return match small_map(&mut ctx.heap, &self.bulk, roots) {
                        Some(map) => CoreYieldStep::Complete {
                            result: map,
                            reductions,
                        },
                        None => bad_arg(reductions),
                    };
                }
                self.phase = FromListPhase::Build {
                    tenths,
                    billed_leaves: 0,
                };
                CoreYieldStep::Yielded { reductions }
            }
            FromListPhase::Build {
                tenths,
                billed_leaves,
            } => {
                // No more leaves than the slice can bill; splitting entries
                // by hash takes some of that work too.
                let units = (budget * 10 / tenths.max(1)).max(1);
                let built = self.bulk.build(&mut ctx.heap, roots, PAIRS, units);
                let leaves = self.bulk.leaves_built();
                self.phase = FromListPhase::Build {
                    tenths,
                    billed_leaves: leaves,
                };
                let reductions = self.bill((leaves - billed_leaves) * tenths);
                match built {
                    Ok(Some(map)) => CoreYieldStep::Complete {
                        result: map,
                        reductions,
                    },
                    Ok(None) => CoreYieldStep::BudgetExhausted { reductions },
                    Err(_) => bad_arg(reductions),
                }
            }
        }
    }
}

/// The flatmap of at most 32 distinct collected pairs.
fn small_map(heap: &mut HeapMut<'_>, bulk: &HamtBulk, roots: &ProcWordVec) -> Option<RawWord> {
    let pairs: Vec<(RawWord, RawWord)> = bulk.pairs(roots, PAIRS).collect();
    let mut map = alloc_flatmap_pairs_raw(heap, &[]).ok()?;
    for (k, v) in pairs {
        map = map_put_raw(heap, map, k, v).ok()?;
    }
    Some(map)
}

fn bad_arg(reductions: u32) -> CoreYieldStep {
    CoreYieldStep::Failed {
        err: BifErr::BadArg,
        culprit: RawWord::nil(),
        reductions,
    }
}

fn proc_words(words: &[RawWord]) -> ProcWordVec {
    let mut roots = ProcWordVec::with_capacity_in(words.len(), OriginAlloc::new());
    roots.extend_from_slice(words);
    roots
}

/// `maps:keys/1` or `maps:values/1` of a hash trie.
///
/// Its roots are the trie, the list built so far, and then the keys or values
/// still to list. It first walks the trie collecting them, then conses them
/// onto the list last first.
pub struct MapList {
    values: bool,
    walk: Option<HamtWalk>,
}

const MAP: usize = 0;
const LIST: usize = 1;

impl MapList {
    /// Continues `maps:keys(Map)`, or `maps:values(Map)` when `values`, over
    /// the trie `map`.
    pub fn start<'call>(map: RawWord, values: bool) -> BifRet<'call> {
        yield_core_bif(
            Box::new(Self {
                values,
                walk: Some(HamtWalk::new()),
            }),
            proc_words(&[map, RawWord::nil()]),
        )
    }
}

impl CoreYieldingBif for MapList {
    fn step(
        &mut self,
        ctx: &mut BifCtx<'_>,
        _atoms: &AtomTable,
        _resources: &mut ColdResourceTable,
        roots: &mut ProcWordVec,
        reductions_budget: u32,
    ) -> CoreYieldStep {
        // Collecting an entry and consing it each cost half an iteration.
        let budget = u64::from(reductions_budget) * MAP_LIST_ITERATIONS_PER_RED * 2;
        let mut used = 0u64;
        if let Some(walk) = &mut self.walk {
            let root = roots[MAP];
            let values = self.values;
            let max = usize::try_from(budget).unwrap_or(usize::MAX);
            let walked = walk.next_leaves(&ctx.heap, root, max, |k, v| {
                roots.push(if values { v } else { k });
            });
            match walked {
                Ok(n) => used += n as u64,
                Err(_) => {
                    return CoreYieldStep::Failed {
                        err: BifErr::BadMap,
                        culprit: root,
                        reductions: reductions(used, MAP_LIST_ITERATIONS_PER_RED * 2),
                    };
                }
            }
            if walk.is_done() {
                self.walk = None;
            }
        }
        if self.walk.is_none() {
            let mut acc = roots[LIST];
            while used < budget && roots.len() > LIST + 1 {
                let w = roots.pop().unwrap_or(RawWord::nil());
                acc = ctx.heap.alloc_cons(w, acc);
                used += 1;
            }
            roots[LIST] = acc;
        }
        let reductions = reductions(used, MAP_LIST_ITERATIONS_PER_RED * 2);
        if self.walk.is_none() && roots.len() == LIST + 1 {
            CoreYieldStep::Complete {
                result: roots[LIST],
                reductions,
            }
        } else {
            CoreYieldStep::BudgetExhausted { reductions }
        }
    }
}

/// `maps:merge(Map1, Map2)` where either map is a hash trie, merged as OTP
/// merges tries (`hashmap_merge`), a flatmap first made a trie as OTP's
/// `map_merge_mixed` does. Its roots are the two tries, then the words the
/// merge in progress holds.
pub struct Merge {
    merge: HamtMerge,
}

/// Whether a `maps:merge/2` of the maps `m1` and `m2` continues in slices.
#[must_use]
pub fn merge_builds_in_slices(heap: &HeapMut<'_>, m1: RawWord, m2: RawWord) -> bool {
    is_hamt(heap, m1) || is_hamt(heap, m2)
}

/// `map` as a trie, and its size.
fn as_trie(heap: &mut HeapMut<'_>, map: RawWord) -> Result<(RawWord, usize), BifErr> {
    if is_hamt(heap, map) {
        let tail = heap.object_tail(map, TAG_BOXED).ok_or(BifErr::BadMap)?;
        let size = dreamvm_core_heap::hamt::hamt_head_size(tail).ok_or(BifErr::BadMap)?;
        return Ok((map, size));
    }
    let pairs = crate::stdlib_ext::collect_map_pairs_in_heap(heap, map)?;
    Ok((alloc_hamt_from_pairs(heap, &pairs), pairs.len()))
}

impl Merge {
    /// Continues `maps:merge(m1, m2)` in slices; both are maps, and neither
    /// is empty.
    pub fn start<'call>(ctx: &mut BifCtx<'call>, m1: RawWord, m2: RawWord) -> BifRet<'call> {
        let (a, size_a) = match as_trie(&mut ctx.heap, m1) {
            Ok(t) => t,
            Err(err) => return BifRet::err(err),
        };
        let (b, size_b) = match as_trie(&mut ctx.heap, m2) {
            Ok(t) => t,
            Err(err) => return BifRet::err(err),
        };
        let merge = HamtMerge::new(a, b, size_a, size_b);
        let mut roots = proc_words(&[a, b]);
        roots.extend(merge.words());
        yield_core_bif(Box::new(Self { merge }), roots)
    }
}

impl CoreYieldingBif for Merge {
    fn step(
        &mut self,
        ctx: &mut BifCtx<'_>,
        _atoms: &AtomTable,
        _resources: &mut ColdResourceTable,
        roots: &mut ProcWordVec,
        reductions_budget: u32,
    ) -> CoreYieldStep {
        // A collection between slices moved the words the merge holds.
        self.merge.set_words(&roots[MERGE_WORDS..]);
        let iterations = u64::from(reductions_budget) * MAP_MERGE_ITERATIONS_PER_RED;
        let (slice, used) = match self.merge.run(&mut ctx.heap, iterations) {
            Ok(done) => done,
            Err(_) => {
                return CoreYieldStep::Failed {
                    err: BifErr::BadMap,
                    culprit: roots[0],
                    reductions: reductions_budget,
                };
            }
        };
        let reductions = u32::try_from(used / MAP_MERGE_ITERATIONS_PER_RED).unwrap_or(u32::MAX);
        match slice {
            MergeSlice::Done(result) => CoreYieldStep::Complete { result, reductions },
            MergeSlice::Paused => {
                roots.truncate(MERGE_WORDS);
                roots.extend(self.merge.words());
                CoreYieldStep::BudgetExhausted { reductions }
            }
        }
    }

    fn trap_mfa(&self) -> Option<crate::compat_v1_shim::TrapMfa> {
        Some(("maps", "merge_trap", 1))
    }
}

/// Where a merge's own words start in its roots, after the two tries.
const MERGE_WORDS: usize = 2;
