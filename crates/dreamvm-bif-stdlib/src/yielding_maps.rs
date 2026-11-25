//! Cooperative chunked `maps:from_list/1`, `maps:from_keys/2`, `maps:merge/2`,
//! `maps:keys/1`, and `maps:values/1` over large maps (`>= 512` pairs).
//!
//! Smaller maps run inline; larger maps yield across turns with power-of-two
//! work rates and report their real public BIF MFA.

use dreamvm_core_heap::cold_resources::ColdResourceTable;
use dreamvm_core_heap::flatmap::{MAX_FLATMAP_ARITY, alloc_flatmap_pairs_raw};
use dreamvm_core_heap::hamt::{
    HamtBulk, HamtMerge, HamtWalk, MergeSlice, alloc_hamt_from_pairs_with_atoms,
    map_put_raw_with_atoms,
};
use dreamvm_core_heap::region::HeapMut;
use dreamvm_core_heap::{OriginAlloc, ProcWordVec};
use dreamvm_core_word::{
    AtomTable, HDR_HAMT_NODE, HDR_SUBTAG_MASK, HDR_TUPLE, RawWord, TAG_BOXED, TAG_CONS, TAG_TUPLE,
};

use dreamvm_core_bif::yielding::{CoreYieldStep, CoreYieldingBif, yield_core_bif};
use dreamvm_core_bif::{BifCtx, BifErr, BifRet};

/// Minimum pair count before map BIFs enter a yielding continuation.
pub const INLINE_MAP_PAIRS: usize = 512;

/// Work items per reduction for chunked map operations (`>> 5`).
const MAP_ITEMS_PER_RED_SHIFT: u32 = 5;
const MAP_ITEMS_PER_RED: u64 = 1 << MAP_ITEMS_PER_RED_SHIFT;

/// Whether `list` has at least [`INLINE_MAP_PAIRS`] cells.
#[must_use]
pub fn list_builds_in_slices(heap: &HeapMut<'_>, mut list: RawWord) -> bool {
    for _ in 0..INLINE_MAP_PAIRS {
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

/// Whether `map` has at least [`INLINE_MAP_PAIRS`] entries and should yield in slices.
#[must_use]
pub fn map_builds_in_slices(heap: &HeapMut<'_>, map: RawWord) -> bool {
    map_entry_count(heap, map).is_some_and(|n| n >= INLINE_MAP_PAIRS)
}

fn map_entry_count(heap: &HeapMut<'_>, map: RawWord) -> Option<usize> {
    let tail = heap.object_tail(map, TAG_BOXED)?;
    let hdr = tail.first()?.0;
    match hdr & HDR_SUBTAG_MASK {
        HDR_HAMT_NODE => dreamvm_core_heap::hamt::hamt_head_size(tail),
        dreamvm_core_word::HDR_FLATMAP => Some(RawWord::header_payload(hdr)),
        _ => None,
    }
}

fn map_subtag(heap: &HeapMut<'_>, map: RawWord) -> Option<u64> {
    let hdr = heap.object_tail(map, TAG_BOXED)?.first()?;
    Some(hdr.0 & HDR_SUBTAG_MASK)
}

#[inline]
fn reductions_for_items(items: u64) -> u32 {
    u32::try_from(items >> MAP_ITEMS_PER_RED_SHIFT).unwrap_or(u32::MAX)
}

enum Walk {
    Done,
    Exhausted,
    Bad,
}

/// `maps:from_list/1` or `maps:from_keys/2` over a large list.
pub struct FromList {
    phase: FromListPhase,
    keys_only: bool,
    bulk: HamtBulk,
}

enum FromListPhase {
    Check,
    Collect,
    Build { built_leaves: u64 },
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
                phase: FromListPhase::Check,
                keys_only,
                bulk: HamtBulk::new(),
            }),
            proc_words(&[list, list, value]),
        )
    }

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

fn pair_of(heap: &HeapMut<'_>, w: RawWord) -> Option<(RawWord, RawWord)> {
    let tuple = heap.object_tail(w, TAG_TUPLE)?;
    let hdr = tuple.first()?.0;
    if (hdr & HDR_SUBTAG_MASK) != HDR_TUPLE || RawWord::header_payload(hdr) != 2 {
        return None;
    }
    Some((*tuple.get(1)?, *tuple.get(2)?))
}

fn walk_list(
    heap: &mut HeapMut<'_>,
    roots: &mut ProcWordVec,
    cells: u64,
    mut visit: impl FnMut(&mut HeapMut<'_>, &mut ProcWordVec, RawWord) -> bool,
) -> (Walk, u64) {
    let mut taken = 0u64;
    loop {
        let cursor = roots[CURSOR];
        if cursor.is_nil() {
            return (Walk::Done, taken);
        }
        if taken >= cells {
            return (Walk::Exhausted, taken);
        }
        let Some(&[head, tail]) = heap.object_tail(cursor, TAG_CONS).and_then(|c| c.get(..2))
        else {
            return (Walk::Bad, taken);
        };
        if !visit(heap, roots, head) {
            return (Walk::Bad, taken);
        }
        roots[CURSOR] = tail;
        taken += 1;
    }
}

impl CoreYieldingBif for FromList {
    fn step(
        &mut self,
        ctx: &mut BifCtx<'_>,
        atoms: &AtomTable,
        _resources: &mut ColdResourceTable,
        roots: &mut ProcWordVec,
        reductions_budget: u32,
    ) -> CoreYieldStep {
        let budget = u64::from(reductions_budget.max(1)) << MAP_ITEMS_PER_RED_SHIFT;
        match self.phase {
            FromListPhase::Check => {
                let keys_only = self.keys_only;
                let (walk, taken) = walk_list(&mut ctx.heap, roots, budget, |heap, _, w| {
                    keys_only || pair_of(heap, w).is_some()
                });
                let reductions = reductions_for_items(taken);
                match walk {
                    Walk::Exhausted => CoreYieldStep::BudgetExhausted {
                        reductions: reductions_budget,
                    },
                    Walk::Bad => bad_arg(reductions.max(1)),
                    Walk::Done => {
                        roots[CURSOR] = roots[LIST_HEAD];
                        self.phase = FromListPhase::Collect;
                        CoreYieldStep::Yielded { reductions }
                    }
                }
            }
            FromListPhase::Collect => {
                let mut taken = 0u64;
                let value = roots[VALUE];
                let mut cursor = roots[CURSOR];
                let mut failed = false;
                while taken < budget && !cursor.is_nil() {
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
                    if self
                        .bulk
                        .add_with_atoms(&ctx.heap, Some(atoms), roots, PAIRS, k, v)
                        .is_err()
                    {
                        failed = true;
                        break;
                    }
                    cursor = tail;
                    taken += 1;
                }
                roots[CURSOR] = cursor;
                let reductions = reductions_for_items(taken);
                if failed {
                    return bad_arg(reductions.max(1));
                }
                if !cursor.is_nil() {
                    return CoreYieldStep::BudgetExhausted {
                        reductions: reductions_budget,
                    };
                }
                if self.bulk.len() <= MAX_FLATMAP_ARITY {
                    return match small_map(&mut ctx.heap, Some(atoms), &self.bulk, roots) {
                        Some(map) => CoreYieldStep::Complete {
                            result: map,
                            reductions,
                        },
                        None => bad_arg(reductions.max(1)),
                    };
                }
                self.phase = FromListPhase::Build { built_leaves: 0 };
                CoreYieldStep::Yielded { reductions }
            }
            FromListPhase::Build { built_leaves } => {
                let built =
                    self.bulk
                        .build_with_atoms(&mut ctx.heap, Some(atoms), roots, PAIRS, budget);
                let leaves = self.bulk.leaves_built();
                self.phase = FromListPhase::Build {
                    built_leaves: leaves,
                };
                let reductions = reductions_for_items(leaves.saturating_sub(built_leaves));
                match built {
                    Ok(Some(map)) => CoreYieldStep::Complete {
                        result: map,
                        reductions,
                    },
                    Ok(None) => CoreYieldStep::BudgetExhausted {
                        reductions: reductions_budget,
                    },
                    Err(_) => bad_arg(reductions.max(1)),
                }
            }
        }
    }
}

fn small_map(
    heap: &mut HeapMut<'_>,
    atoms: Option<&AtomTable>,
    bulk: &HamtBulk,
    roots: &ProcWordVec,
) -> Option<RawWord> {
    let pairs: Vec<(RawWord, RawWord)> = bulk.pairs(roots, PAIRS).collect();
    let mut map = alloc_flatmap_pairs_raw(heap, &[]).ok()?;
    for (k, v) in pairs {
        map = map_put_raw_with_atoms(heap, atoms, map, k, v).ok()?;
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

/// `maps:keys/1` or `maps:values/1` over a large hash trie.
pub struct MapList {
    values: bool,
    walk: Option<HamtWalk>,
}

const MAP: usize = 0;
const LIST: usize = 1;

impl MapList {
    /// Continues `maps:keys(Map)` or `maps:values(Map)` in slices.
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
        let budget = u64::from(reductions_budget.max(1)) << MAP_ITEMS_PER_RED_SHIFT;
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
                        reductions: reductions_for_items(used).max(1),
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
        let reductions = reductions_for_items(used);
        if self.walk.is_none() && roots.len() == LIST + 1 {
            CoreYieldStep::Complete {
                result: roots[LIST],
                reductions,
            }
        } else {
            CoreYieldStep::BudgetExhausted {
                reductions: reductions_budget,
            }
        }
    }
}

/// `maps:merge(Map1, Map2)` over large maps (`size(m1) + size(m2) >= 512`).
pub struct Merge {
    merge: HamtMerge,
}

/// Whether `maps:merge/2` over `m1` and `m2` continues in slices.
#[must_use]
pub fn merge_builds_in_slices(heap: &HeapMut<'_>, m1: RawWord, m2: RawWord) -> bool {
    let n1 = map_entry_count(heap, m1).unwrap_or(0);
    let n2 = map_entry_count(heap, m2).unwrap_or(0);
    n1.saturating_add(n2) >= INLINE_MAP_PAIRS
}

/// Converts `map` to a trie with the lookup identity context, so a closure key
/// routes by the same hash a contextual lookup uses, not by its generation's
/// packed coordinates.
fn as_trie(
    heap: &mut HeapMut<'_>,
    map: RawWord,
    atoms: &AtomTable,
) -> Result<(RawWord, usize), BifErr> {
    if is_hamt(heap, map) {
        let tail = heap.object_tail(map, TAG_BOXED).ok_or(BifErr::BadMap)?;
        let size = dreamvm_core_heap::hamt::hamt_head_size(tail).ok_or(BifErr::BadMap)?;
        return Ok((map, size));
    }
    let pairs = crate::stdlib_ext::collect_map_pairs_in_heap(heap, map)?;
    Ok((
        alloc_hamt_from_pairs_with_atoms(heap, Some(atoms), &pairs),
        pairs.len(),
    ))
}

impl Merge {
    /// Continues `maps:merge(m1, m2)` in slices; both are non-empty maps.
    pub fn start<'call>(
        ctx: &mut BifCtx<'call>,
        atoms: &AtomTable,
        m1: RawWord,
        m2: RawWord,
    ) -> BifRet<'call> {
        let (a, size_a) = match as_trie(&mut ctx.heap, m1, atoms) {
            Ok(t) => t,
            Err(err) => return BifRet::err(err),
        };
        let (b, size_b) = match as_trie(&mut ctx.heap, m2, atoms) {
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
        atoms: &AtomTable,
        _resources: &mut ColdResourceTable,
        roots: &mut ProcWordVec,
        reductions_budget: u32,
    ) -> CoreYieldStep {
        self.merge.set_words(&roots[MERGE_WORDS..]);
        let iterations = u64::from(reductions_budget.max(1)) << MAP_ITEMS_PER_RED_SHIFT;
        let (slice, used) = match self
            .merge
            .run_with_atoms(&mut ctx.heap, Some(atoms), iterations)
        {
            Ok(done) => done,
            Err(_) => {
                return CoreYieldStep::Failed {
                    err: BifErr::BadMap,
                    culprit: roots[0],
                    reductions: reductions_budget,
                };
            }
        };
        let reductions = reductions_for_items(used);
        match slice {
            MergeSlice::Done(result) => CoreYieldStep::Complete { result, reductions },
            MergeSlice::Paused => {
                roots.truncate(MERGE_WORDS);
                roots.extend(self.merge.words());
                CoreYieldStep::BudgetExhausted {
                    reductions: reductions_budget,
                }
            }
        }
    }
}

const MERGE_WORDS: usize = 2;

const _: () = assert!(MAP_ITEMS_PER_RED == 32);
