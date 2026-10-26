//! Shared checked route layout for resident HAMT producers.

use super::FragmentObjectShape;
use super::persistent_map_store::{PersistentMapRejection, ResidentMapHashNode};

/// Failure while preparing a canonical HAMT route layout.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum HamtLayoutRejection {
    Allocation,
    Capacity,
    InvalidInput,
}

/// The checked postorder layout shared by process and Fragment word writers.
pub(super) struct HamtRouteLayout {
    pub(super) bitmap: u16,
    pub(super) children: Vec<HamtRouteNode>,
    pub(super) head_offset: usize,
    pub(super) physical_words: usize,
    pub(super) semantic_words: u64,
    pub(super) starts: Vec<HamtRouteStart>,
}

/// One route node with its final relative physical coordinate.
pub(super) enum HamtRouteNode {
    Leaf {
        pair: usize,
        offset: usize,
    },
    Bitmap {
        bitmap: u16,
        children: Vec<HamtRouteNode>,
        offset: usize,
    },
    Collision {
        pairs: Vec<HamtRouteLeaf>,
        offset: usize,
    },
}

/// One leaf coordinate retained by an ordered collision tuple.
pub(super) struct HamtRouteLeaf {
    pub(super) pair: usize,
    pub(super) offset: usize,
}

/// One allocation start in the postorder route layout.
pub(super) struct HamtRouteStart {
    pub(super) offset: usize,
    pub(super) shape: FragmentObjectShape,
    pub(super) private: bool,
}

/// Build the shared low-nibble-first HAMT route and physical layout.
///
/// `hashes` is indexed by source pair ordinal. `pair_order` gives canonical
/// map order, which is retained at full-hash collision leaves.
pub(super) fn build_hamt_route_layout(
    hashes: &[u64],
    pair_order: &[usize],
) -> Result<HamtRouteLayout, HamtLayoutRejection> {
    let mut preparation = HamtRouteLayoutPreparation::new(hashes.len())?;
    loop {
        if let (Some(layout), _) = preparation.advance(hashes, pair_order, usize::MAX)? {
            return Ok(layout);
        }
    }
}

/// Retained preparation for the same route consumed by all word writers.
/// Reservations precede cooperative fills; one step validates or places one
/// pair, one private allocation, or one fixed-width bitmap node.
pub(super) struct HamtRouteLayoutPreparation {
    pair_count: usize,
    seen: Vec<bool>,
    next_order: usize,
    stack: Vec<RouteFrame>,
    cursor: usize,
    starts: Vec<HamtRouteStart>,
    complete: bool,
}

struct RouteFrame {
    entries: Vec<usize>,
    depth: usize,
    next: usize,
    groups: [Vec<usize>; 16],
    slot: usize,
    bitmap: u16,
    children: Vec<HamtRouteNode>,
    leaves: Vec<HamtRouteLeaf>,
    semantic_words: u64,
}

impl RouteFrame {
    fn new(entries: Vec<usize>, depth: usize) -> Self {
        Self {
            entries,
            depth,
            next: 0,
            groups: core::array::from_fn(|_| Vec::new()),
            slot: 0,
            bitmap: 0,
            children: Vec::new(),
            leaves: Vec::new(),
            semantic_words: if depth == 0 { 2 } else { 1 },
        }
    }
}

impl HamtRouteLayoutPreparation {
    pub(super) fn new(pair_count: usize) -> Result<Self, HamtLayoutRejection> {
        if pair_count == 0 {
            return Err(HamtLayoutRejection::InvalidInput);
        }
        let mut seen = Vec::new();
        seen.try_reserve_exact(pair_count)
            .map_err(|_| HamtLayoutRejection::Allocation)?;
        let mut stack = Vec::new();
        stack
            .try_reserve_exact(17)
            .map_err(|_| HamtLayoutRejection::Allocation)?;
        let mut entries = Vec::new();
        entries
            .try_reserve_exact(pair_count)
            .map_err(|_| HamtLayoutRejection::Allocation)?;
        stack.push(RouteFrame::new(entries, 0));
        Ok(Self {
            pair_count,
            seen,
            next_order: 0,
            stack,
            cursor: 0,
            starts: Vec::new(),
            complete: false,
        })
    }

    pub(super) fn advance(
        &mut self,
        hashes: &[u64],
        pair_order: &[usize],
        budget: usize,
    ) -> Result<(Option<HamtRouteLayout>, usize), HamtLayoutRejection> {
        if self.complete || hashes.len() != self.pair_count || pair_order.len() != self.pair_count {
            return Err(HamtLayoutRejection::InvalidInput);
        }
        let mut work = 0;
        while work < budget {
            if self.seen.len() < self.pair_count {
                self.seen.push(false);
                work += 1;
                continue;
            }
            if self.next_order < self.pair_count {
                let pair = pair_order[self.next_order];
                let seen = self
                    .seen
                    .get_mut(pair)
                    .ok_or(HamtLayoutRejection::InvalidInput)?;
                if core::mem::replace(seen, true) {
                    return Err(HamtLayoutRejection::InvalidInput);
                }
                self.stack[0].entries.push(pair);
                self.next_order += 1;
                work += 1;
                continue;
            }
            let frame = self
                .stack
                .last_mut()
                .ok_or(HamtLayoutRejection::InvalidInput)?;
            let node = if frame.depth > 0 && frame.entries.len() == 1 {
                let offset = self.cursor;
                self.cursor = self
                    .cursor
                    .checked_add(2)
                    .ok_or(HamtLayoutRejection::Capacity)?;
                push_start(
                    &mut self.starts,
                    HamtRouteStart {
                        offset,
                        shape: FragmentObjectShape::Cons,
                        private: true,
                    },
                )?;
                Some((
                    HamtRouteNode::Leaf {
                        pair: frame.entries[0],
                        offset,
                    },
                    2,
                ))
            } else if frame.depth == 16 {
                if frame.next < frame.entries.len() {
                    let pair = frame.entries[frame.next];
                    if hashes[pair] != hashes[frame.entries[0]] {
                        return Err(HamtLayoutRejection::InvalidInput);
                    }
                    let offset = self.cursor;
                    self.cursor = self
                        .cursor
                        .checked_add(2)
                        .ok_or(HamtLayoutRejection::Capacity)?;
                    push_start(
                        &mut self.starts,
                        HamtRouteStart {
                            offset,
                            shape: FragmentObjectShape::Cons,
                            private: true,
                        },
                    )?;
                    push_fallible(&mut frame.leaves, HamtRouteLeaf { pair, offset })?;
                    frame.semantic_words = frame
                        .semantic_words
                        .checked_add(3)
                        .ok_or(HamtLayoutRejection::Capacity)?;
                    frame.next += 1;
                    work += 1;
                    continue;
                }
                let offset = self.cursor;
                self.cursor = self
                    .cursor
                    .checked_add(
                        frame
                            .leaves
                            .len()
                            .checked_add(1)
                            .ok_or(HamtLayoutRejection::Capacity)?,
                    )
                    .ok_or(HamtLayoutRejection::Capacity)?;
                push_start(
                    &mut self.starts,
                    HamtRouteStart {
                        offset,
                        shape: FragmentObjectShape::Tuple,
                        private: true,
                    },
                )?;
                Some((
                    HamtRouteNode::Collision {
                        pairs: core::mem::take(&mut frame.leaves),
                        offset,
                    },
                    frame.semantic_words,
                ))
            } else {
                if frame.next < frame.entries.len() {
                    let pair = frame.entries[frame.next];
                    push_fallible(
                        &mut frame.groups[hamt_route_index(hashes[pair], frame.depth)],
                        pair,
                    )?;
                    frame.next += 1;
                    work += 1;
                    continue;
                }
                // The radix is fixed, so selecting the next child is bounded.
                while frame.slot < 16 && frame.groups[frame.slot].is_empty() {
                    frame.slot += 1;
                }
                if frame.slot < 16 {
                    let slot = frame.slot;
                    frame.slot += 1;
                    frame.bitmap |= 1 << slot;
                    let entries = core::mem::take(&mut frame.groups[slot]);
                    let depth = frame.depth + 1;
                    self.stack.push(RouteFrame::new(entries, depth));
                    work += 1;
                    continue;
                }
                if frame.children.is_empty() {
                    return Err(HamtLayoutRejection::InvalidInput);
                }
                let offset = self.cursor;
                let overhead = if frame.depth == 0 { 3 } else { 2 };
                self.cursor = self
                    .cursor
                    .checked_add(
                        frame
                            .children
                            .len()
                            .checked_add(overhead)
                            .ok_or(HamtLayoutRejection::Capacity)?,
                    )
                    .ok_or(HamtLayoutRejection::Capacity)?;
                push_start(
                    &mut self.starts,
                    HamtRouteStart {
                        offset,
                        shape: FragmentObjectShape::HamtMap,
                        private: frame.depth != 0,
                    },
                )?;
                let semantic_words = frame
                    .semantic_words
                    .checked_add(
                        u64::try_from(frame.children.len())
                            .map_err(|_| HamtLayoutRejection::Capacity)?,
                    )
                    .ok_or(HamtLayoutRejection::Capacity)?;
                if frame.depth == 0 {
                    let layout = HamtRouteLayout {
                        bitmap: frame.bitmap,
                        children: core::mem::take(&mut frame.children),
                        head_offset: offset,
                        physical_words: self.cursor,
                        semantic_words,
                        starts: core::mem::take(&mut self.starts),
                    };
                    self.complete = true;
                    return Ok((Some(layout), work + 1));
                }
                Some((
                    HamtRouteNode::Bitmap {
                        bitmap: frame.bitmap,
                        children: core::mem::take(&mut frame.children),
                        offset,
                    },
                    semantic_words,
                ))
            };
            if let Some((node, words)) = node {
                self.stack.pop();
                let parent = self
                    .stack
                    .last_mut()
                    .ok_or(HamtLayoutRejection::InvalidInput)?;
                parent.semantic_words = parent
                    .semantic_words
                    .checked_add(words)
                    .ok_or(HamtLayoutRejection::Capacity)?;
                push_fallible(&mut parent.children, node)?;
            }
            work += 1;
        }
        Ok((None, work))
    }
}

impl RouteFrame {
    fn new(entries: Vec<usize>, depth: usize) -> Self {
        Self {
            entries,
            depth,
            next: 0,
            groups: core::array::from_fn(|_| Vec::new()),
            slot: 0,
            bitmap: 0,
            children: Vec::new(),
            leaves: Vec::new(),
            semantic_words: if depth == 0 { 2 } else { 1 },
        }
    }
}

impl HamtRouteLayoutPreparation {
    pub(super) fn new(pair_count: usize) -> Result<Self, HamtLayoutRejection> {
        if pair_count == 0 {
            return Err(HamtLayoutRejection::InvalidInput);
        }
        let mut seen = Vec::new();
        seen.try_reserve_exact(pair_count)
            .map_err(|_| HamtLayoutRejection::Allocation)?;
        let mut stack = Vec::new();
        stack
            .try_reserve_exact(17)
            .map_err(|_| HamtLayoutRejection::Allocation)?;
        let mut entries = Vec::new();
        entries
            .try_reserve_exact(pair_count)
            .map_err(|_| HamtLayoutRejection::Allocation)?;
        let mut requested_payload_upper_bound = 0;
        charge_new_capacity(&seen, 0, &mut requested_payload_upper_bound)?;
        charge_new_capacity(&stack, 0, &mut requested_payload_upper_bound)?;
        charge_new_capacity(&entries, 0, &mut requested_payload_upper_bound)?;
        stack.push(RouteFrame::new(entries, 0));
        Ok(Self {
            pair_count,
            seen,
            next_order: 0,
            stack,
            cursor: 0,
            starts: Vec::new(),
            complete: false,
            requested_payload_upper_bound,
        })
    }

    pub(super) fn advance(
        &mut self,
        hashes: &[u64],
        pair_order: &[usize],
        budget: usize,
    ) -> Result<(Option<HamtRouteLayout>, usize), HamtLayoutRejection> {
        if self.complete || hashes.len() != self.pair_count || pair_order.len() != self.pair_count {
            return Err(HamtLayoutRejection::InvalidInput);
        }
        let mut work = 0;
        while work < budget {
            if self.seen.len() < self.pair_count {
                self.seen.push(false);
                work += 1;
                continue;
            }
            if self.next_order < self.pair_count {
                let pair = pair_order[self.next_order];
                let seen = self
                    .seen
                    .get_mut(pair)
                    .ok_or(HamtLayoutRejection::InvalidInput)?;
                if core::mem::replace(seen, true) {
                    return Err(HamtLayoutRejection::InvalidInput);
                }
                self.stack[0].entries.push(pair);
                self.next_order += 1;
                work += 1;
                continue;
            }
            let frame = self
                .stack
                .last_mut()
                .ok_or(HamtLayoutRejection::InvalidInput)?;
            let node = if frame.depth > 0 && frame.entries.len() == 1 {
                let offset = self.cursor;
                self.cursor = self
                    .cursor
                    .checked_add(2)
                    .ok_or(HamtLayoutRejection::Capacity)?;
                push_start(
                    &mut self.starts,
                    HamtRouteStart {
                        offset,
                        shape: FragmentObjectShape::Cons,
                        private: true,
                    },
                    &mut self.requested_payload_upper_bound,
                )?;
                Some((
                    HamtRouteNode::Leaf {
                        pair: frame.entries[0],
                        offset,
                    },
                    2,
                ))
            } else if frame.depth == 16 {
                if frame.next < frame.entries.len() {
                    let pair = frame.entries[frame.next];
                    if hashes[pair] != hashes[frame.entries[0]] {
                        return Err(HamtLayoutRejection::InvalidInput);
                    }
                    let offset = self.cursor;
                    self.cursor = self
                        .cursor
                        .checked_add(2)
                        .ok_or(HamtLayoutRejection::Capacity)?;
                    push_start(
                        &mut self.starts,
                        HamtRouteStart {
                            offset,
                            shape: FragmentObjectShape::Cons,
                            private: true,
                        },
                        &mut self.requested_payload_upper_bound,
                    )?;
                    push_fallible(
                        &mut frame.leaves,
                        HamtRouteLeaf { pair, offset },
                        &mut self.requested_payload_upper_bound,
                    )?;
                    frame.semantic_words = frame
                        .semantic_words
                        .checked_add(3)
                        .ok_or(HamtLayoutRejection::Capacity)?;
                    frame.next += 1;
                    work += 1;
                    continue;
                }
                let offset = self.cursor;
                self.cursor = self
                    .cursor
                    .checked_add(
                        frame
                            .leaves
                            .len()
                            .checked_add(1)
                            .ok_or(HamtLayoutRejection::Capacity)?,
                    )
                    .ok_or(HamtLayoutRejection::Capacity)?;
                push_start(
                    &mut self.starts,
                    HamtRouteStart {
                        offset,
                        shape: FragmentObjectShape::Tuple,
                        private: true,
                    },
                    &mut self.requested_payload_upper_bound,
                )?;
                Some((
                    HamtRouteNode::Collision {
                        pairs: core::mem::take(&mut frame.leaves),
                        offset,
                    },
                    frame.semantic_words,
                ))
            } else {
                if frame.next < frame.entries.len() {
                    let pair = frame.entries[frame.next];
                    push_fallible(
                        &mut frame.groups[hamt_route_index(hashes[pair], frame.depth)],
                        pair,
                        &mut self.requested_payload_upper_bound,
                    )?;
                    frame.next += 1;
                    work += 1;
                    continue;
                }
                // The radix is fixed, so selecting the next child is bounded.
                while frame.slot < 16 && frame.groups[frame.slot].is_empty() {
                    frame.slot += 1;
                }
                if frame.slot < 16 {
                    let slot = frame.slot;
                    frame.slot += 1;
                    frame.bitmap |= 1 << slot;
                    let entries = core::mem::take(&mut frame.groups[slot]);
                    let depth = frame.depth + 1;
                    self.stack.push(RouteFrame::new(entries, depth));
                    work += 1;
                    continue;
                }
                if frame.children.is_empty() {
                    return Err(HamtLayoutRejection::InvalidInput);
                }
                let offset = self.cursor;
                let overhead = if frame.depth == 0 { 3 } else { 2 };
                self.cursor = self
                    .cursor
                    .checked_add(
                        frame
                            .children
                            .len()
                            .checked_add(overhead)
                            .ok_or(HamtLayoutRejection::Capacity)?,
                    )
                    .ok_or(HamtLayoutRejection::Capacity)?;
                push_start(
                    &mut self.starts,
                    HamtRouteStart {
                        offset,
                        shape: FragmentObjectShape::HamtMap,
                        private: frame.depth != 0,
                    },
                    &mut self.requested_payload_upper_bound,
                )?;
                let semantic_words = frame
                    .semantic_words
                    .checked_add(
                        u64::try_from(frame.children.len())
                            .map_err(|_| HamtLayoutRejection::Capacity)?,
                    )
                    .ok_or(HamtLayoutRejection::Capacity)?;
                if frame.depth == 0 {
                    let layout = HamtRouteLayout {
                        bitmap: frame.bitmap,
                        children: core::mem::take(&mut frame.children),
                        head_offset: offset,
                        physical_words: self.cursor,
                        semantic_words,
                        starts: core::mem::take(&mut self.starts),
                    };
                    self.complete = true;
                    return Ok((Some(layout), work + 1));
                }
                Some((
                    HamtRouteNode::Bitmap {
                        bitmap: frame.bitmap,
                        children: core::mem::take(&mut frame.children),
                        offset,
                    },
                    semantic_words,
                ))
            };
            if let Some((node, words)) = node {
                self.stack.pop();
                let parent = self
                    .stack
                    .last_mut()
                    .ok_or(HamtLayoutRejection::InvalidInput)?;
                parent.semantic_words = parent
                    .semantic_words
                    .checked_add(words)
                    .ok_or(HamtLayoutRejection::Capacity)?;
                push_fallible(
                    &mut parent.children,
                    node,
                    &mut self.requested_payload_upper_bound,
                )?;
            }
            work += 1;
        }
        Ok((None, work))
    }
}

fn charge_new_capacity<T>(
    values: &Vec<T>,
    old_capacity: usize,
    upper_bound: &mut u64,
) -> Result<(), HamtLayoutRejection> {
    if values.capacity() != old_capacity {
        let bytes = values
            .capacity()
            .checked_mul(core::mem::size_of::<T>())
            .and_then(|bytes| u64::try_from(bytes).ok())
            .ok_or(HamtLayoutRejection::Capacity)?;
        *upper_bound = upper_bound
            .checked_add(bytes)
            .ok_or(HamtLayoutRejection::Capacity)?;
    }
    Ok(())
}

fn push_fallible<T>(
    values: &mut Vec<T>,
    value: T,
    upper_bound: &mut u64,
) -> Result<(), HamtLayoutRejection> {
    let old_capacity = values.capacity();
    values
        .try_reserve(1)
        .map_err(|_| HamtLayoutRejection::Allocation)?;
    charge_new_capacity(values, old_capacity, upper_bound)?;
    values.push(value);
    Ok(())
}

fn push_start(
    starts: &mut Vec<HamtRouteStart>,
    start: HamtRouteStart,
    upper_bound: &mut u64,
) -> Result<(), HamtLayoutRejection> {
    push_fallible(starts, start, upper_bound)
}

pub(super) const fn hamt_route_index(hash: u64, depth: usize) -> usize {
    ((hash >> (depth * 4)) & 0xf) as usize
}

#[cfg(test)]
mod tests {
    use super::{HamtRouteNode, build_hamt_route_layout};

    #[test]
    fn full_hash_collision_keeps_every_routing_level_and_pair_order() {
        let hashes = [0x1234_5678_9abc_def0, 0x1234_5678_9abc_def0];
        let order = [1, 0];
        let layout = build_hamt_route_layout(&hashes, &order)
            .expect("two ordered entries form a collision route");

        let mut node = layout
            .children
            .first()
            .expect("the head has one occupied slot");
        let mut bitmap_depth = 0;
        loop {
            match node {
                HamtRouteNode::Bitmap { children, .. } => {
                    bitmap_depth += 1;
                    node = children.first().expect("same hashes share each nibble");
                }
                HamtRouteNode::Collision { pairs, .. } => {
                    assert_eq!(bitmap_depth, 15);
                    assert_eq!(pairs.len(), 2);
                    assert_eq!(pairs[0].pair, order[0]);
                    assert_eq!(pairs[1].pair, order[1]);
                    break;
                }
                HamtRouteNode::Leaf { .. } => panic!("two same-hash entries collide"),
            }
        }
        assert_eq!(layout.physical_words, 56);
        assert_eq!(layout.semantic_words, 40);
    }

    #[test]
    fn high_nibble_difference_is_found_after_the_shared_prefix() {
        let hashes = [0, 1_u64 << 60];
        let order = [0, 1];
        let layout =
            build_hamt_route_layout(&hashes, &order).expect("distinct full hashes form a route");

        let mut node = layout
            .children
            .first()
            .expect("the head has one occupied low-nibble slot");
        for _ in 0..14 {
            let HamtRouteNode::Bitmap { children, .. } = node else {
                panic!("all lower nibbles match");
            };
            assert_eq!(children.len(), 1);
            node = &children[0];
        }
        let HamtRouteNode::Bitmap { children, .. } = node else {
            panic!("the high nibble owns the final bitmap");
        };
        assert_eq!(children.len(), 2);
        assert!(
            children
                .iter()
                .all(|child| matches!(child, HamtRouteNode::Leaf { .. }))
        );
    }
}

// Hash traversal projects the same route that the output writers consume.
impl HamtRouteLayout {
    fn hash_children(
        &self,
        path: [u8; 16],
        depth: u8,
    ) -> Result<HamtRouteHashChildren<'_>, PersistentMapRejection> {
        let invalid = || PersistentMapRejection::InvalidFragmentProjection;
        let mut children = self.children.as_slice();
        for level in 0..usize::from(depth) {
            let node = children
                .get(usize::from(*path.get(level).ok_or_else(invalid)?))
                .ok_or_else(invalid)?;
            match node {
                HamtRouteNode::Bitmap {
                    children: nested, ..
                } => children = nested,
                HamtRouteNode::Collision { pairs, .. } if level + 1 == usize::from(depth) => {
                    return Ok(HamtRouteHashChildren::Collision(pairs));
                }
                _ => return Err(invalid()),
            }
        }
        Ok(HamtRouteHashChildren::Nodes(children))
    }

    pub(super) fn hash_root<Object: Copy>(
        &self,
        object: Object,
        pair_count: usize,
    ) -> ResidentMapHashNode<Object> {
        let tag = if self.bitmap == u16::MAX {
            crate::otp_hamt::OtpHamtHashNodeTag::HeadArray16 { size: pair_count }
        } else {
            crate::otp_hamt::OtpHamtHashNodeTag::HeadBitmap { size: pair_count }
        };
        ResidentMapHashNode::new(object, [0; 16], 0, tag, self.children.len())
    }

    pub(super) fn hash_child<Object: Copy>(
        &self,
        parent: ResidentMapHashNode<Object>,
        index: usize,
    ) -> Result<HamtRouteHashChild<Object>, PersistentMapRejection> {
        let invalid = || PersistentMapRejection::InvalidFragmentProjection;
        if index >= parent.child_count() {
            return Err(invalid());
        }
        let nodes = match self.hash_children(parent.path(), parent.depth())? {
            HamtRouteHashChildren::Collision(pairs) => {
                return pairs
                    .get(index)
                    .map(|leaf| HamtRouteHashChild::Pair(leaf.pair))
                    .ok_or_else(invalid);
            }
            HamtRouteHashChildren::Nodes(nodes) => nodes,
        };
        let node = nodes.get(index).ok_or_else(invalid)?;
        let (tag, count) = match node {
            HamtRouteNode::Leaf { pair, .. } => return Ok(HamtRouteHashChild::Pair(*pair)),
            HamtRouteNode::Bitmap { children, .. } => {
                (crate::otp_hamt::OtpHamtHashNodeTag::Bitmap, children.len())
            }
            HamtRouteNode::Collision { pairs, .. } => (
                crate::otp_hamt::OtpHamtHashNodeTag::Collision { len: pairs.len() },
                pairs.len(),
            ),
        };
        let mut path = parent.path();
        *path
            .get_mut(usize::from(parent.depth()))
            .ok_or_else(invalid)? = u8::try_from(index).map_err(|_| invalid())?;
        Ok(HamtRouteHashChild::Node(ResidentMapHashNode::new(
            parent.object(),
            path,
            parent.depth() + 1,
            tag,
            count,
        )))
    }
}

enum HamtRouteHashChildren<'a> {
    Nodes(&'a [HamtRouteNode]),
    Collision(&'a [HamtRouteLeaf]),
}

pub(super) enum HamtRouteHashChild<Object> {
    Node(ResidentMapHashNode<Object>),
    Pair(usize),
}

#[cfg(test)]
mod cursor_tests {
    use super::*;

    #[test]
    fn route_preparation_bounds_wide_collision_and_zero_budget() {
        let hashes = vec![0; 512];
        let order = (0..hashes.len()).rev().collect::<Vec<_>>();
        let mut preparation = HamtRouteLayoutPreparation::new(hashes.len()).unwrap();
        let (pending, work) = preparation.advance(&hashes, &order, 0).unwrap();
        assert!(pending.is_none());
        assert_eq!(work, 0);
        assert!(preparation.seen.is_empty());
        let layout = loop {
            let (layout, work) = preparation.advance(&hashes, &order, 1).unwrap();
            assert_eq!(work, 1);
            if let Some(layout) = layout {
                break layout;
            }
        };
        let mut children = layout.children.as_slice();
        loop {
            assert_eq!(children.len(), 1);
            match &children[0] {
                HamtRouteNode::Bitmap {
                    children: nested, ..
                } => children = nested,
                HamtRouteNode::Collision { pairs, .. } => {
                    assert_eq!(
                        pairs.iter().map(|leaf| leaf.pair).collect::<Vec<_>>(),
                        order
                    );
                    break;
                }
                HamtRouteNode::Leaf { .. } => {
                    panic!("a full hash collision retains its ordered tuple")
                }
            }
        }
        assert_eq!(
            layout.starts.iter().filter(|start| !start.private).count(),
            1
        );
        assert_eq!(layout.starts.last().unwrap().offset, layout.head_offset);
    }
}
