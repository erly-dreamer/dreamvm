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
/// over `n` of them, in
/// tenths. OTP validates and collects the list and then sorts it by hash, so
/// the cost grows with `log2(n)`; the line is fitted to the pinned OTP's
/// figures for 1,000, 20,000 and 100,000 associations, which it meets within
/// six percent.
fn from_list_tenths_per_pair(n: u64) -> u64 {
    114 + 14 * u64::from(n.max(1).ilog2())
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
/// Its roots are the list cursor, the map built so far, the list, and for
/// `from_keys` the value. It first walks the list to check it and count its
/// elements, as OTP validates before it builds, then puts them in list order,
/// so a later key replaces an earlier one and the map is a flatmap exactly
/// when at most 32 keys are distinct. Both BIFs share OTP's hashmap build
/// (`hashmap_from_validated_list`), so they bill alike.
pub struct FromList {
    phase: FromListPhase,
    /// `from_keys`: every key maps to `roots[VALUE]`.
    keys_only: bool,
}

enum FromListPhase {
    /// `walked` cells checked so far.
    Check { walked: u64 },
    /// Putting associations; each costs `tenths` tenths of an iteration.
    Build { tenths: u64 },
}

const CURSOR: usize = 0;
const ACC: usize = 1;
const LIST_HEAD: usize = 2;
const VALUE: usize = 3;

impl FromList {
    /// Continues `maps:from_list(List)` in slices.
    pub fn start<'call>(ctx: &mut BifCtx<'call>, list: RawWord) -> BifRet<'call> {
        let empty = match alloc_flatmap_pairs_raw(&mut ctx.heap, &[]) {
            Ok(map) => map,
            Err(_) => return BifRet::err(BifErr::SystemLimit),
        };
        yield_core_bif(
            Box::new(Self {
                phase: FromListPhase::Check { walked: 0 },
                keys_only: false,
            }),
            proc_words(&[list, empty, list]),
        )
    }

    /// Continues `maps:from_keys(Keys, Value)` in slices.
    pub fn start_keys<'call>(
        ctx: &mut BifCtx<'call>,
        keys: RawWord,
        value: RawWord,
    ) -> BifRet<'call> {
        let empty = match alloc_flatmap_pairs_raw(&mut ctx.heap, &[]) {
            Ok(map) => map,
            Err(_) => return BifRet::err(BifErr::SystemLimit),
        };
        yield_core_bif(
            Box::new(Self {
                phase: FromListPhase::Check { walked: 0 },
                keys_only: true,
            }),
            proc_words(&[keys, empty, keys, value]),
        )
    }

    /// The association element `w` stands for, if it is one.
    fn association(
        &self,
        heap: &HeapMut<'_>,
        roots: &ProcWordVec,
        w: RawWord,
    ) -> Option<(RawWord, RawWord)> {
        if self.keys_only {
            Some((w, roots[VALUE]))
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
        match &mut self.phase {
            FromListPhase::Check { walked } => {
                let before = *walked;
                let keys_only = self.keys_only;
                let walk = walk_list(&mut ctx.heap, roots, budget, walked, |heap, _, w| {
                    keys_only || pair_of(heap, w).is_some()
                });
                let reductions = reductions(*walked - before, FROM_LIST_ITERATIONS_PER_RED);
                match walk {
                    Walk::Exhausted => CoreYieldStep::BudgetExhausted { reductions },
                    Walk::Bad => bad_arg(reductions),
                    Walk::Done => {
                        // The check bills one iteration a pair of the total.
                        let tenths = from_list_tenths_per_pair(*walked).saturating_sub(10);
                        roots[CURSOR] = roots[LIST_HEAD];
                        self.phase = FromListPhase::Build { tenths };
                        CoreYieldStep::Yielded { reductions }
                    }
                }
            }
            FromListPhase::Build { tenths } => {
                let tenths = *tenths;
                let pairs = (budget * 10 / tenths).max(1);
                let mut put = 0;
                let this = &*self;
                let walk = walk_list(&mut ctx.heap, roots, pairs, &mut put, |heap, roots, w| {
                    let Some((k, v)) = this.association(heap, roots, w) else {
                        return false;
                    };
                    put_into(heap, roots, ACC, k, v)
                });
                let reductions = reductions(put * tenths / 10, FROM_LIST_ITERATIONS_PER_RED);
                finish_build(walk, roots, reductions)
            }
        }
    }
}

/// Puts `k => v` into the map at `roots[acc]`.
fn put_into(
    heap: &mut HeapMut<'_>,
    roots: &mut ProcWordVec,
    acc: usize,
    k: RawWord,
    v: RawWord,
) -> bool {
    match map_put_raw(heap, roots[acc], k, v) {
        Ok(map) => {
            roots[acc] = map;
            true
        }
        Err(_) => false,
    }
}

fn finish_build(walk: Walk, roots: &ProcWordVec, reductions: u32) -> CoreYieldStep {
    match walk {
        Walk::Done => CoreYieldStep::Complete {
            result: roots[ACC],
            reductions,
        },
        Walk::Exhausted => CoreYieldStep::BudgetExhausted { reductions },
        Walk::Bad => bad_arg(reductions),
    }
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
            while used < budget {
                let before = roots.len();
                let values = self.values;
                let next = walk.next_node(&ctx.heap, root, |k, v| {
                    roots.push(if values { v } else { k });
                });
                match next.map_err(|_| BifErr::BadMap) {
                    Ok(true) => used += (roots.len() - before) as u64,
                    Ok(false) => {
                        self.walk = None;
                        break;
                    }
                    Err(err) => {
                        return CoreYieldStep::Failed {
                            err,
                            culprit: root,
                            reductions: reductions(used, MAP_LIST_ITERATIONS_PER_RED * 2),
                        };
                    }
                }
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
}

/// Where a merge's own words start in its roots, after the two tries.
const MERGE_WORDS: usize = 2;
