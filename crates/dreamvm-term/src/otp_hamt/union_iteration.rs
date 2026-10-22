//! Borrowed routing over the disjoint base and overlay of one map.
//!
//! Only packed paths and checkpoints leave this loan. A singleton leaf acts
//! as a virtual unary trie when its peer still has children at that depth.

use super::*;

enum SideNode<'a, K, V> {
    Empty,
    Entry(&'a Entry<K, V>),
    Node(OtpHamtHashNode<'a, K, V>),
}

impl<K, V> Copy for SideNode<'_, K, V> {}
impl<K, V> Clone for SideNode<'_, K, V> {
    fn clone(&self) -> Self {
        *self
    }
}

struct Side<'a, K, V> {
    node: SideNode<'a, K, V>,
    packed: u64,
    depth: usize,
    len: usize,
}

impl<'a, K, V> Side<'a, K, V> {
    fn new(map: &'a OtpHamtMap<K, V>) -> Self {
        Self {
            node: map.hash_root_node().map_or(SideNode::Empty, SideNode::Node),
            packed: 0,
            depth: 0,
            len: map.len(),
        }
    }

    fn singleton(&self) -> bool {
        matches!(self.node, SideNode::Entry(_))
    }

    fn empty(&self) -> bool {
        matches!(self.node, SideNode::Empty)
    }

    fn bitmap(&self, depth: usize) -> u16 {
        match self.node {
            SideNode::Empty => 0,
            SideNode::Entry(entry) => 1 << ((entry.hash.get() >> (depth * 4)) & 15),
            SideNode::Node(node) => node.bitmap(),
        }
    }

    fn descend(&mut self, depth: usize, nibble: u32) {
        let bitmap = self.bitmap(depth);
        let bit = 1_u16 << nibble;
        if bitmap & bit == 0 {
            self.node = SideNode::Empty;
            return;
        }
        if let SideNode::Node(node) = self.node {
            let rank = (bitmap & (bit - 1)).count_ones() as usize;
            self.packed |= (rank as u64) << (depth * 4);
            self.depth = depth + 1;
            self.node = match node.child(rank).expect("occupied map child exists") {
                OtpHamtHashChild::Entry(entry) => SideNode::Entry(entry),
                OtpHamtHashChild::Node(node) => SideNode::Node(node),
            };
        }
    }

    fn run(self) -> OtpHamtUnionRun<'a, K, V> {
        let len = match self.node {
            SideNode::Empty => 0,
            SideNode::Entry(_) => 1,
            SideNode::Node(node) => {
                assert!(matches!(node.tag(), OtpHamtHashNodeTag::Collision { .. }));
                node.child_count()
            }
        };
        OtpHamtUnionRun { side: self, len }
    }
}

/// One borrowed full-hash run. Its physical checkpoint is rederived from the
/// current loan; consumers retain only that inert coordinate under a version.
pub(crate) struct OtpHamtUnionRun<'a, K, V> {
    side: Side<'a, K, V>,
    len: usize,
}

impl<'a, K, V> OtpHamtUnionRun<'a, K, V> {
    pub(crate) const fn len(&self) -> usize {
        self.len
    }

    pub(crate) fn entry(&self, member: usize) -> Option<&'a Entry<K, V>> {
        match self.side.node {
            SideNode::Empty => None,
            SideNode::Entry(entry) => (member == 0).then_some(entry),
            SideNode::Node(node) => match node.child(member)? {
                OtpHamtHashChild::Entry(entry) => Some(entry),
                OtpHamtHashChild::Node(_) => unreachable!("collision members are leaves"),
            },
        }
    }

    /// Select one entry directly without claiming a sequential DFS prefix.
    pub(crate) fn checkpoint(&self, member: usize) -> Option<OtpHamtIterationEntryCheckpoint> {
        self.entry(member)?;
        let collision = matches!(self.side.node, SideNode::Node(_));
        Some(OtpHamtIterationEntryCheckpoint {
            collision,
            depth: self.side.depth,
            len: self.side.len,
            packed: self.side.packed,
            member,
        })
    }
}

/// An inert selected entry coordinate, never a sequential cursor or work bill.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct OtpHamtIterationEntryCheckpoint {
    collision: bool,
    depth: usize,
    len: usize,
    packed: u64,
    member: usize,
}

impl OtpHamtIterationEntryCheckpoint {
    pub(crate) fn with_member(self, member: usize) -> Self {
        Self { member, ..self }
    }
}

impl<K, V> OtpHamtMap<K, V> {
    pub(super) fn iteration_entry_from_selected(
        &self,
        selected: OtpHamtIterationEntryCheckpoint,
    ) -> Result<&Entry<K, V>, OtpHamtResumeError> {
        self.entry_at_route(
            IterDirection::Forward,
            if selected.collision {
                CursorCheckpointKind::Collision
            } else {
                CursorCheckpointKind::Direct
            },
            selected.depth,
            selected.len,
            selected.packed,
            selected.member,
        )
    }
}

pub(crate) struct OtpHamtUnionSelection<'a, K, V, L, W> {
    pub(crate) base: OtpHamtUnionRun<'a, K, V>,
    pub(crate) overlay: OtpHamtUnionRun<'a, L, W>,
    /// Rank within the merged exact-order collision run, in traversal direction.
    pub(crate) member: usize,
    /// The following union leaf. A collision node is always consumed whole.
    pub(crate) next: Option<[u64; 2]>,
}

/// Decode a packed UNION rank path through the existing immutable owners.
/// High digits after an ordinary leaf are ignored, matching map_next.
/// A full-hash collision preserves every unary level before its member digit.
pub(crate) fn select_union_iteration<'a, K, V, L, W>(
    base: &'a OtpHamtMap<K, V>,
    overlay: &'a OtpHamtMap<L, W>,
    path: [u64; 2],
    reverse: bool,
) -> Result<OtpHamtUnionSelection<'a, K, V, L, W>, ()> {
    let mut base = Side::new(base);
    let mut overlay = Side::new(overlay);
    let mut ranks = [0_usize; LEVELS];
    let mut counts = [0_usize; LEVELS];
    let mut depth = 0;
    while depth < LEVELS {
        let bitmap = base.bitmap(depth) | overlay.bitmap(depth);
        let count = bitmap.count_ones() as usize;
        let rank = ((path[0] >> (depth * 4)) & 15) as usize;
        if rank >= count {
            return Err(());
        }
        ranks[depth] = rank;
        counts[depth] = count;
        let mut physical = if reverse { count - rank - 1 } else { rank };
        let mut selected = bitmap;
        while physical > 0 {
            selected &= selected - 1;
            physical -= 1;
        }
        let nibble = selected.trailing_zeros();
        base.descend(depth, nibble);
        overlay.descend(depth, nibble);
        depth += 1;
        if (base.singleton() && overlay.empty()) || (overlay.singleton() && base.empty()) {
            break;
        }
    }
    let base = base.run();
    let overlay = overlay.run();
    let member = if depth == LEVELS && base.len + overlay.len > 1 {
        (path[1] & 15) as usize
    } else {
        0
    };
    if member >= base.len + overlay.len {
        return Err(());
    }
    let mut next = None;
    for level in (0..depth).rev() {
        if ranks[level] + 1 < counts[level] {
            ranks[level] += 1;
            let mut packed = 0;
            for (index, rank) in ranks[..=level].iter().enumerate() {
                packed |= (*rank as u64) << (index * 4);
            }
            next = Some([packed, 0]);
            break;
        }
    }
    Ok(OtpHamtUnionSelection {
        base,
        overlay,
        member,
        next,
    })
}
