//! `maps:merge/2` of two hash tries as OTP merges them (`hashmap_merge` in
//! `erl_map.c`): both tries are walked depth first at once, a subtree only
//! one side has is reused whole, and only nodes holding both sides' entries
//! are built. The merge runs in slices of OTP's loop iterations, eight to a
//! reduction (`MAP_MERGE_LOOP_FACTOR`).
//!
//! OTP keeps raw pointers into both tries and turns off collection while it
//! traps. Here the merge keeps every heap word it holds in [`HamtMerge::words`]
//! between slices, which the caller roots and writes back after a collection
//! through [`HamtMerge::set_words`].

use dreamvm_core_word::RawWord;

use crate::hamt::{alloc_hamt_node, hamt_children, hamt_keys_eq_in_heap, is_leaf, read_leaf_kv};
use crate::region::{HeapErr, HeapMut};

/// OTP's merge loop iterations per reduction (`MAP_MERGE_LOOP_FACTOR`).
pub const MAP_MERGE_ITERATIONS_PER_RED: u64 = 8;

/// The deepest bitmap level; entries whose hashes agree past it share a
/// collision node (`HAMT_MAX_LEVEL`).
const HAMT_MAX_LEVEL: usize = 16;

/// One side of the node pair a frame merges: a trie node, a leaf, or a
/// collision node, and the next of its children to take.
#[derive(Clone, Copy)]
struct Side {
    word: RawWord,
    leaf: bool,
    pos: usize,
    /// Leaves taking part in a collision merge (`coll_sz`), `0` if none.
    coll: usize,
}

impl Side {
    fn new(word: RawWord) -> Self {
        Self {
            word,
            leaf: false,
            pos: 0,
            coll: 0,
        }
    }

    /// The next child to take: the leaf itself for a leaf.
    fn next(&self, heap: &HeapMut<'_>) -> Result<RawWord, HeapErr> {
        if self.leaf {
            return Ok(self.word);
        }
        hamt_children(heap, self.word)?
            .get(self.pos)
            .copied()
            .ok_or(HeapErr::BadMap)
    }

    /// The leaves a collision merge takes from this side, in term order.
    fn collision_leaves(&self, heap: &HeapMut<'_>) -> Result<Vec<RawWord>, HeapErr> {
        if self.leaf {
            Ok(vec![self.word])
        } else {
            Ok(hamt_children(heap, self.word)?.to_vec())
        }
    }
}

/// A pair of nodes being merged (`HashmapMergePStackType`).
struct Frame {
    a: Side,
    b: Side,
    abm: u32,
    bbm: u32,
    rbm: u32,
    /// `&1`: entries only `a` has; `&2`: entries only `b` has.
    mix: u8,
    /// The merged node's children so far.
    built: Vec<RawWord>,
}

impl Frame {
    fn new(a: RawWord, b: RawWord) -> Self {
        Self {
            a: Side::new(a),
            b: Side::new(b),
            abm: 0,
            bbm: 0,
            rbm: 0,
            mix: 0,
            built: Vec::new(),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    /// Classify the top frame's nodes (`recurse:`).
    Recurse,
    /// Take the top frame's next children (`resume_from_trap:`).
    Resume,
}

/// What a slice of a merge ended with.
pub enum MergeSlice {
    /// The merged map.
    Done(RawWord),
    /// The slice's iterations ran out.
    Paused,
}

/// A `maps:merge(A, B)` of two tries in progress; `B`'s values win.
pub struct HamtMerge {
    frames: Vec<Frame>,
    phase: Phase,
    /// The merged map's size so far: both sizes, less each key they share.
    size: i64,
}

impl HamtMerge {
    /// Starts merging the tries `a` and `b`, of `size_a` and `size_b` entries.
    #[must_use]
    pub fn new(a: RawWord, b: RawWord, size_a: usize, size_b: usize) -> Self {
        Self {
            frames: vec![Frame::new(a, b)],
            phase: Phase::Recurse,
            size: (size_a + size_b) as i64,
        }
    }

    /// The heap words the merge holds, for its caller to root between slices.
    pub fn words(&self) -> impl Iterator<Item = RawWord> + '_ {
        self.frames.iter().flat_map(|f| {
            [f.a.word, f.b.word]
                .into_iter()
                .chain(f.built.iter().copied())
        })
    }

    /// Stores collected words back, in [`Self::words`] order.
    pub fn set_words(&mut self, mut words: &[RawWord]) {
        for f in &mut self.frames {
            let (head, rest) = words.split_at(2 + f.built.len());
            f.a.word = head[0];
            f.b.word = head[1];
            f.built.copy_from_slice(&head[2..]);
            words = rest;
        }
    }

    /// Runs up to `iterations` of OTP's merge loop and reports how many it
    /// ran. `Err` reports a malformed trie.
    pub fn run(
        &mut self,
        heap: &mut HeapMut<'_>,
        iterations: u64,
    ) -> Result<(MergeSlice, u64), HeapErr> {
        let mut left = iterations;
        let mut res: Option<RawWord> = None;
        if self.phase == Phase::Recurse {
            res = self.classify(heap)?;
        }
        let mut resume = self.phase == Phase::Resume;
        loop {
            if !resume {
                // `merge_nodes:`
                let lvl = self.frames.len() - 1;
                if let Some(r) = res.take() {
                    if lvl == 0 {
                        return Ok((MergeSlice::Done(r), iterations - left));
                    }
                    let child = self.frames.pop().ok_or(HeapErr::BadMap)?;
                    let parent = self.frames.last_mut().ok_or(HeapErr::BadMap)?;
                    parent.built.push(r);
                    parent.mix |= child.mix;
                    if parent.rbm != 0 {
                        parent.a.pos += 1;
                        parent.b.pos += 1;
                    }
                } else if lvl < HAMT_MAX_LEVEL {
                    let top = self.top()?;
                    top.built.clear();
                    top.rbm = top.abm | top.bbm;
                } else {
                    res = Some(self.merge_collision(heap)?);
                    self.top()?.mix = 3;
                    continue;
                }
                if left <= 1 {
                    self.phase = Phase::Resume;
                    return Ok((MergeSlice::Paused, iterations));
                }
                left -= 1;
            }
            resume = false;
            // `resume_from_trap:` take the top frame's children by bit.
            let top = self.top()?;
            let mut clash = None;
            while top.rbm != 0 {
                let bit = top.rbm & top.rbm.wrapping_neg();
                top.rbm ^= bit;
                if top.abm & bit != 0 {
                    if top.bbm & bit != 0 {
                        clash = Some(Frame::new(top.a.next(heap)?, top.b.next(heap)?));
                        break;
                    }
                    top.built.push(top.a.next(heap)?);
                    top.a.pos += 1;
                    top.mix |= 1;
                } else {
                    top.built.push(top.b.next(heap)?);
                    top.b.pos += 1;
                    top.mix |= 2;
                }
            }
            if let Some(frame) = clash {
                self.frames.push(frame);
                res = self.classify(heap)?;
                continue;
            }
            res = Some(self.finish_node(heap)?);
        }
    }

    fn top(&mut self) -> Result<&mut Frame, HeapErr> {
        self.frames.last_mut().ok_or(HeapErr::BadMap)
    }

    /// Classifies the top frame's two nodes (`recurse:`): the merged subtree
    /// when it is already known, otherwise each side's bitmap or collision
    /// leaves.
    fn classify(&mut self, heap: &HeapMut<'_>) -> Result<Option<RawWord>, HeapErr> {
        let lvl = self.frames.len() - 1;
        let mut size = self.size;
        let top = self.frames.last_mut().ok_or(HeapErr::BadMap)?;
        let (a, b) = (top.a.word, top.b.word);
        let res = if a == b {
            size -= if is_leaf(b) {
                1
            } else {
                subtree_size(heap, b)? as i64
            };
            Some(a)
        } else {
            let a_leaf = is_leaf(a);
            if a_leaf && is_leaf(b) {
                let (ka, _) = read_leaf_kv(heap, a)?;
                let (kb, _) = read_leaf_kv(heap, b)?;
                if hamt_keys_eq_in_heap(heap, ka, kb) {
                    // OTP assumes the values differ and takes `b`'s.
                    size -= 1;
                    top.mix = 2;
                    self.size = size;
                    return Ok(Some(b));
                }
            }
            classify_side(heap, &mut top.a, &mut top.abm, lvl)?;
            classify_side(heap, &mut top.b, &mut top.bbm, lvl)?;
            None
        };
        self.size = size;
        Ok(res)
    }

    /// Merges the top frame's collision leaves in term order; `b` wins a key
    /// both have (`merge_collision_node`).
    fn merge_collision(&mut self, heap: &mut HeapMut<'_>) -> Result<RawWord, HeapErr> {
        let top = self.frames.last_mut().ok_or(HeapErr::BadMap)?;
        let la = top.a.collision_leaves(heap)?;
        let lb = top.b.collision_leaves(heap)?;
        let (mut ia, mut ib) = (0, 0);
        let mut merged = Vec::with_capacity(la.len() + lb.len());
        while ia < la.len() && ib < lb.len() {
            let (ka, _) = read_leaf_kv(heap, la[ia])?;
            let (kb, _) = read_leaf_kv(heap, lb[ib])?;
            let cmp = crate::compare::beam_cmp_in_heap(heap, ka, kb, true);
            if cmp.is_lt() {
                merged.push(la[ia]);
                ia += 1;
            } else {
                merged.push(lb[ib]);
                ib += 1;
                if cmp.is_eq() {
                    ia += 1;
                    self.size -= 1;
                }
            }
        }
        merged.extend_from_slice(&la[ia..]);
        merged.extend_from_slice(&lb[ib..]);
        top.a.coll = 0;
        top.b.coll = 0;
        let hdr = RawWord::hamt_collision_header(merged.len());
        Ok(alloc_hamt_node(heap, hdr, &merged))
    }

    /// The top frame's merged node once its children are taken.
    fn finish_node(&mut self, heap: &mut HeapMut<'_>) -> Result<RawWord, HeapErr> {
        let lvl = self.frames.len() - 1;
        let size = self.size;
        let top = self.frames.last_mut().ok_or(HeapErr::BadMap)?;
        Ok(match top.mix {
            0 | 1 => top.a.word,
            2 => top.b.word,
            _ => {
                let bitmap = (top.abm | top.bbm) as u16;
                if lvl == 0 {
                    let mut words = Vec::with_capacity(1 + top.built.len());
                    words.push(RawWord::small(size));
                    words.extend_from_slice(&top.built);
                    alloc_hamt_node(heap, RawWord::hamt_head_header(bitmap), &words)
                } else {
                    alloc_hamt_node(heap, RawWord::hamt_inner_header(bitmap), &top.built)
                }
            }
        })
    }
}

/// Sets `side`'s bitmap, or its collision leaves past the last level.
fn classify_side(
    heap: &HeapMut<'_>,
    side: &mut Side,
    bitmap: &mut u32,
    lvl: usize,
) -> Result<(), HeapErr> {
    if is_leaf(side.word) {
        side.leaf = true;
        if lvl < HAMT_MAX_LEVEL {
            let (key, _) = read_leaf_kv(heap, side.word)?;
            let hash = crate::etf_wire::otp_map_hash(heap, key);
            *bitmap = 1 << ((hash >> (4 * lvl)) & 0xF);
        } else {
            side.coll = 1;
        }
        return Ok(());
    }
    let tail = heap
        .object_tail(side.word, dreamvm_core_word::TAG_BOXED)
        .ok_or(HeapErr::BadMap)?;
    let hdr = tail.first().ok_or(HeapErr::BadMap)?.0;
    side.pos = 0;
    if RawWord::is_hamt_collision(hdr) {
        side.coll = RawWord::hamt_child_len(hdr);
    } else {
        *bitmap = RawWord::hamt_bitmap(hdr);
    }
    Ok(())
}

/// The number of entries under the trie node `node` (`hashmap_subtree_size`).
fn subtree_size(heap: &HeapMut<'_>, node: RawWord) -> Result<usize, HeapErr> {
    let mut size = 0;
    let mut stack = vec![node];
    while let Some(w) = stack.pop() {
        if is_leaf(w) {
            size += 1;
        } else {
            stack.extend_from_slice(hamt_children(heap, w)?);
        }
    }
    Ok(size)
}
