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
    if hashes.is_empty() || hashes.len() != pair_order.len() {
        return Err(HamtLayoutRejection::InvalidInput);
    }
    let mut seen = Vec::new();
    seen.try_reserve_exact(hashes.len())
        .map_err(|_| HamtLayoutRejection::Allocation)?;
    seen.resize(hashes.len(), false);
    for pair in pair_order.iter().copied() {
        let slot = seen
            .get_mut(pair)
            .ok_or(HamtLayoutRejection::InvalidInput)?;
        if core::mem::replace(slot, true) {
            return Err(HamtLayoutRejection::InvalidInput);
        }
    }

    let mut groups: [Vec<usize>; 16] = core::array::from_fn(|_| Vec::new());
    for pair in pair_order.iter().copied() {
        let slot = hamt_route_index(hashes[pair], 0);
        push_fallible(&mut groups[slot], pair)?;
    }

    let child_count = groups.iter().filter(|group| !group.is_empty()).count();
    if child_count == 0 {
        return Err(HamtLayoutRejection::InvalidInput);
    }
    let mut children = Vec::new();
    children
        .try_reserve_exact(child_count)
        .map_err(|_| HamtLayoutRejection::Allocation)?;
    let mut starts = Vec::new();
    let mut cursor = 0_usize;
    let mut bitmap = 0_u16;
    let mut semantic_words = 2_u64;
    for (slot, entries) in groups.into_iter().enumerate() {
        if entries.is_empty() {
            continue;
        }
        bitmap |= 1_u16 << slot;
        let (child, child_words) =
            build_private_node(entries, 1, hashes, &mut cursor, &mut starts)?;
        semantic_words = semantic_words
            .checked_add(child_words)
            .ok_or(HamtLayoutRejection::Capacity)?;
        children.push(child);
    }

    let head_offset = cursor;
    cursor = cursor
        .checked_add(
            children
                .len()
                .checked_add(3)
                .ok_or(HamtLayoutRejection::Capacity)?,
        )
        .ok_or(HamtLayoutRejection::Capacity)?;
    push_start(
        &mut starts,
        HamtRouteStart {
            offset: head_offset,
            shape: FragmentObjectShape::HamtMap,
            private: false,
        },
    )?;
    semantic_words = semantic_words
        .checked_add(u64::try_from(children.len()).map_err(|_| HamtLayoutRejection::Capacity)?)
        .ok_or(HamtLayoutRejection::Capacity)?;

    Ok(HamtRouteLayout {
        bitmap,
        children,
        head_offset,
        physical_words: cursor,
        semantic_words,
        starts,
    })
}

fn build_private_node(
    entries: Vec<usize>,
    depth: usize,
    hashes: &[u64],
    cursor: &mut usize,
    starts: &mut Vec<HamtRouteStart>,
) -> Result<(HamtRouteNode, u64), HamtLayoutRejection> {
    if entries.is_empty() || depth > 16 {
        return Err(HamtLayoutRejection::InvalidInput);
    }
    if entries.len() == 1 {
        let offset = *cursor;
        *cursor = cursor.checked_add(2).ok_or(HamtLayoutRejection::Capacity)?;
        push_start(
            starts,
            HamtRouteStart {
                offset,
                shape: FragmentObjectShape::Cons,
                private: true,
            },
        )?;
        return Ok((
            HamtRouteNode::Leaf {
                pair: entries[0],
                offset,
            },
            2,
        ));
    }
    if depth == 16 {
        let first_hash = *hashes
            .get(entries[0])
            .ok_or(HamtLayoutRejection::InvalidInput)?;
        if !entries
            .iter()
            .all(|pair| hashes.get(*pair).copied() == Some(first_hash))
        {
            return Err(HamtLayoutRejection::InvalidInput);
        }
        let mut leaves = Vec::new();
        leaves
            .try_reserve_exact(entries.len())
            .map_err(|_| HamtLayoutRejection::Allocation)?;
        let mut semantic_words = 1_u64;
        for pair in entries {
            let offset = *cursor;
            *cursor = cursor.checked_add(2).ok_or(HamtLayoutRejection::Capacity)?;
            push_start(
                starts,
                HamtRouteStart {
                    offset,
                    shape: FragmentObjectShape::Cons,
                    private: true,
                },
            )?;
            leaves.push(HamtRouteLeaf { pair, offset });
            semantic_words = semantic_words
                .checked_add(3)
                .ok_or(HamtLayoutRejection::Capacity)?;
        }
        let offset = *cursor;
        *cursor = cursor
            .checked_add(
                leaves
                    .len()
                    .checked_add(1)
                    .ok_or(HamtLayoutRejection::Capacity)?,
            )
            .ok_or(HamtLayoutRejection::Capacity)?;
        push_start(
            starts,
            HamtRouteStart {
                offset,
                shape: FragmentObjectShape::Tuple,
                private: true,
            },
        )?;
        return Ok((
            HamtRouteNode::Collision {
                pairs: leaves,
                offset,
            },
            semantic_words,
        ));
    }

    let mut groups: [Vec<usize>; 16] = core::array::from_fn(|_| Vec::new());
    for pair in entries {
        let hash = *hashes.get(pair).ok_or(HamtLayoutRejection::InvalidInput)?;
        push_fallible(&mut groups[hamt_route_index(hash, depth)], pair)?;
    }
    let child_count = groups.iter().filter(|group| !group.is_empty()).count();
    if child_count == 0 {
        return Err(HamtLayoutRejection::InvalidInput);
    }
    let mut children = Vec::new();
    children
        .try_reserve_exact(child_count)
        .map_err(|_| HamtLayoutRejection::Allocation)?;
    let mut bitmap = 0_u16;
    let mut semantic_words = 1_u64;
    for (slot, entries) in groups.into_iter().enumerate() {
        if entries.is_empty() {
            continue;
        }
        bitmap |= 1_u16 << slot;
        let (child, child_words) = build_private_node(entries, depth + 1, hashes, cursor, starts)?;
        semantic_words = semantic_words
            .checked_add(child_words)
            .ok_or(HamtLayoutRejection::Capacity)?;
        children.push(child);
    }
    let offset = *cursor;
    *cursor = cursor
        .checked_add(
            children
                .len()
                .checked_add(2)
                .ok_or(HamtLayoutRejection::Capacity)?,
        )
        .ok_or(HamtLayoutRejection::Capacity)?;
    push_start(
        starts,
        HamtRouteStart {
            offset,
            shape: FragmentObjectShape::HamtMap,
            private: true,
        },
    )?;
    semantic_words = semantic_words
        .checked_add(u64::try_from(children.len()).map_err(|_| HamtLayoutRejection::Capacity)?)
        .ok_or(HamtLayoutRejection::Capacity)?;
    Ok((
        HamtRouteNode::Bitmap {
            bitmap,
            children,
            offset,
        },
        semantic_words,
    ))
}

fn push_fallible<T>(values: &mut Vec<T>, value: T) -> Result<(), HamtLayoutRejection> {
    values
        .try_reserve(1)
        .map_err(|_| HamtLayoutRejection::Allocation)?;
    values.push(value);
    Ok(())
}

fn push_start(
    starts: &mut Vec<HamtRouteStart>,
    start: HamtRouteStart,
) -> Result<(), HamtLayoutRejection> {
    starts
        .try_reserve(1)
        .map_err(|_| HamtLayoutRejection::Allocation)?;
    starts.push(start);
    Ok(())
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
