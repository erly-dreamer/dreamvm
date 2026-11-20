//! Map BIFs over large inputs that build their result in bounded slices, as
//! OTP's trapping `maps:from_list/1`, `maps:from_keys/2`, `maps:merge/2`,
//! `maps:keys/1` and `maps:values/1` do.
//!
//! Each continuation keeps the heap words it needs between slices in its
//! `roots`, which the runtime traces and updates across collections, and bills
//! its work in reductions measured against the pinned OTP.

use dreamvm_core_heap::cold_resources::ColdResourceTable;
use dreamvm_core_heap::flatmap::{MAX_FLATMAP_ARITY, alloc_flatmap_pairs_raw};
use dreamvm_core_heap::hamt::map_put_raw;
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

/// Iterations one association costs `maps:from_list/1` over `n` of them, in
/// tenths. OTP validates and collects the list and then sorts it by hash, so
/// the cost grows with `log2(n)`; the line is fitted to the pinned OTP's
/// figures for 1,000, 20,000 and 100,000 associations, which it meets within
/// six percent.
fn from_list_tenths_per_pair(n: u64) -> u64 {
    114 + 14 * u64::from(n.max(1).ilog2())
}

/// `maps:from_keys/2` costs the pinned OTP 40 iterations, one reduction, a key.
const FROM_KEYS_ITERATIONS_PER_KEY: u64 = 40;

/// `maps:merge/2` bills a reduction for every few associations it puts.
const MERGE_PUTS_PER_RED: u64 = 3;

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

/// `maps:from_list/1` over a long list.
///
/// Its roots are the list cursor and the map built so far. It first walks the
/// list to check it and count its associations, as OTP validates before it
/// builds, then puts them in list order, so a later key replaces an earlier
/// one and the map is a flatmap exactly when at most 32 keys are distinct.
pub struct FromList {
    phase: FromListPhase,
}

enum FromListPhase {
    /// `walked` cells checked so far.
    Check { walked: u64 },
    /// Putting associations; each costs `tenths` tenths of an iteration.
    Build { tenths: u64 },
}

const CURSOR: usize = 0;
const ACC: usize = 1;

impl FromList {
    /// Continues `maps:from_list(List)` in slices.
    pub fn start<'call>(ctx: &mut BifCtx<'call>, list: RawWord) -> BifRet<'call> {
        let empty = match alloc_flatmap_pairs_raw(&mut ctx.heap, &[]) {
            Ok(map) => map,
            Err(_) => return BifRet::err(BifErr::SystemLimit),
        };
        let roots = proc_words(&[list, empty, list]);
        yield_core_bif(
            Box::new(Self {
                phase: FromListPhase::Check { walked: 0 },
            }),
            roots,
        )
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
                let walk = walk_list(&mut ctx.heap, roots, budget, walked, |heap, _, w| {
                    pair_of(heap, w).is_some()
                });
                let reductions = reductions(*walked - before, FROM_LIST_ITERATIONS_PER_RED);
                match walk {
                    Walk::Exhausted => CoreYieldStep::BudgetExhausted { reductions },
                    Walk::Bad => bad_arg(reductions),
                    Walk::Done => {
                        // The check bills one iteration a pair of the total.
                        let tenths = from_list_tenths_per_pair(*walked).saturating_sub(10);
                        roots[CURSOR] = roots[2];
                        self.phase = FromListPhase::Build { tenths };
                        CoreYieldStep::Yielded { reductions }
                    }
                }
            }
            FromListPhase::Build { tenths } => {
                let tenths = *tenths;
                let pairs = (budget * 10 / tenths).max(1);
                let mut put = 0;
                let walk = walk_list(&mut ctx.heap, roots, pairs, &mut put, |heap, roots, w| {
                    let Some((k, v)) = pair_of(heap, w) else {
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

/// `maps:from_keys/2` over a long list. Its roots are the list cursor, the
/// map built so far and the value; an improper list fails once it is reached.
pub struct FromKeys;

const VALUE: usize = 2;

impl FromKeys {
    /// Continues `maps:from_keys(Keys, Value)` in slices.
    pub fn start<'call>(ctx: &mut BifCtx<'call>, keys: RawWord, value: RawWord) -> BifRet<'call> {
        let empty = match alloc_flatmap_pairs_raw(&mut ctx.heap, &[]) {
            Ok(map) => map,
            Err(_) => return BifRet::err(BifErr::SystemLimit),
        };
        yield_core_bif(Box::new(Self), proc_words(&[keys, empty, value]))
    }
}

impl CoreYieldingBif for FromKeys {
    fn step(
        &mut self,
        ctx: &mut BifCtx<'_>,
        _atoms: &AtomTable,
        _resources: &mut ColdResourceTable,
        roots: &mut ProcWordVec,
        reductions_budget: u32,
    ) -> CoreYieldStep {
        let budget = u64::from(reductions_budget) * FROM_LIST_ITERATIONS_PER_RED;
        let keys = (budget / FROM_KEYS_ITERATIONS_PER_KEY).max(1);
        let mut put = 0;
        let walk = walk_list(&mut ctx.heap, roots, keys, &mut put, |heap, roots, k| {
            let v = roots[VALUE];
            put_into(heap, roots, ACC, k, v)
        });
        let reductions = reductions(
            put * FROM_KEYS_ITERATIONS_PER_KEY,
            FROM_LIST_ITERATIONS_PER_RED,
        );
        finish_build(walk, roots, reductions)
    }
}

/// A hash trie walked a node at a time across slices, in the order the
/// direct `maps:keys/1` lists it: each node's leaves last child first, then
/// its subnodes first child first.
///
/// Pending nodes are kept as child-index paths from the trie's root, which
/// stays rooted, so the walk itself holds no heap words.
struct TrieWalk {
    pending: Vec<NodePath>,
}

/// The child indices from a trie's root to one of its nodes.
#[derive(Clone, Copy, Default)]
struct NodePath {
    len: u8,
    steps: [u8; 8],
}

impl TrieWalk {
    fn new() -> Self {
        Self {
            pending: vec![NodePath::default()],
        }
    }

    /// Visits the leaves of the next pending node of the trie `root`; `false`
    /// once the walk is complete. `Err` reports a malformed trie.
    fn next_node(
        &mut self,
        heap: &HeapMut<'_>,
        root: RawWord,
        mut leaf: impl FnMut(RawWord, RawWord),
    ) -> Result<bool, BifErr> {
        let Some(path) = self.pending.pop() else {
            return Ok(false);
        };
        let mut node = root;
        for &step in &path.steps[..usize::from(path.len)] {
            node = *trie_children(heap, node)?
                .get(usize::from(step))
                .ok_or(BifErr::BadMap)?;
        }
        // Subnodes are pushed last first, so the first is visited next.
        let children = trie_children(heap, node)?;
        for (i, &child) in children.iter().enumerate().rev() {
            if let Some(&[k, v]) = heap.object_tail(child, TAG_CONS).and_then(|c| c.get(..2)) {
                leaf(k, v);
            } else {
                let mut sub = path;
                let depth = usize::from(path.len);
                *sub.steps.get_mut(depth).ok_or(BifErr::BadMap)? = i as u8;
                sub.len += 1;
                self.pending.push(sub);
            }
        }
        Ok(true)
    }
}

fn trie_children<'h>(heap: &'h HeapMut<'_>, node: RawWord) -> Result<&'h [RawWord], BifErr> {
    let tail = heap.object_tail(node, TAG_BOXED).ok_or(BifErr::BadMap)?;
    let hdr = tail.first().ok_or(BifErr::BadMap)?.0;
    if (hdr & HDR_SUBTAG_MASK) != HDR_HAMT_NODE {
        return Err(BifErr::BadMap);
    }
    tail.get(1..1 + RawWord::hamt_child_len(hdr))
        .ok_or(BifErr::BadMap)
}

/// `maps:keys/1` or `maps:values/1` of a hash trie.
///
/// Its roots are the trie, the list built so far, and then the keys or values
/// still to list. It first walks the trie collecting them, then conses them
/// onto the list last first.
pub struct MapList {
    values: bool,
    walk: Option<TrieWalk>,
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
                walk: Some(TrieWalk::new()),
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
                match walk.next_node(&ctx.heap, root, |k, v| {
                    roots.push(if values { v } else { k });
                }) {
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

/// `maps:merge(Map1, Map2)` where either map is a hash trie: puts each of
/// `Map2`'s associations into `Map1`. Its roots are the map built so far and
/// `Map2`.
pub struct Merge {
    walk: Option<TrieWalk>,
}

const MERGED: usize = 0;
const SOURCE: usize = 1;

/// Whether a `maps:merge/2` of the maps `m1` and `m2` continues in slices.
#[must_use]
pub fn merge_builds_in_slices(heap: &HeapMut<'_>, m1: RawWord, m2: RawWord) -> bool {
    is_hamt(heap, m1) || is_hamt(heap, m2)
}

impl Merge {
    /// Continues `maps:merge(m1, m2)` in slices; both are maps.
    pub fn start<'call>(heap: &HeapMut<'_>, m1: RawWord, m2: RawWord) -> BifRet<'call> {
        let walk = is_hamt(heap, m2).then(TrieWalk::new);
        yield_core_bif(Box::new(Self { walk }), proc_words(&[m1, m2]))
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
        let source = roots[SOURCE];
        let budget = u64::from(reductions_budget) * MERGE_PUTS_PER_RED;
        let mut put = 0u64;
        let mut pairs = Vec::new();
        loop {
            pairs.clear();
            let more = match &mut self.walk {
                Some(walk) => walk.next_node(&ctx.heap, source, |k, v| pairs.push((k, v))),
                // A flatmap source has at most 32 associations, put at once.
                None => crate::stdlib_ext::collect_map_pairs_in_heap(&ctx.heap, source).map(|p| {
                    pairs = p;
                    false
                }),
            };
            let more = match more {
                Ok(more) => more,
                Err(err) => {
                    return CoreYieldStep::Failed {
                        err,
                        culprit: source,
                        reductions: reductions(put, MERGE_PUTS_PER_RED),
                    };
                }
            };
            for &(k, v) in &pairs {
                if !put_into(&mut ctx.heap, roots, MERGED, k, v) {
                    return bad_arg(reductions(put, MERGE_PUTS_PER_RED));
                }
                put += 1;
            }
            let reductions = reductions(put, MERGE_PUTS_PER_RED);
            if !more {
                return CoreYieldStep::Complete {
                    result: roots[MERGED],
                    reductions,
                };
            }
            if put >= budget {
                return CoreYieldStep::BudgetExhausted { reductions };
            }
        }
    }
}
