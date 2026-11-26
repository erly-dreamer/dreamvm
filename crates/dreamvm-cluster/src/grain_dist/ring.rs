//! 128-virtual-node `(NodeName, creation)` consistent-hash arbiter ring.
//!
//! Separates **authority** (which node arbitrates single-activation and epochs for a
//! [`GrainKey`]) from **residence** ([`GrainDirectory`]), and keys every member by its
//! `(NodeName, creation)` incarnation so a crashed node restarting under the same
//! `NodeName` with a fresh `creation` advances an admitted view and invalidates stale
//! directory entries.

#![forbid(unsafe_code)]

use dreamvm_core_actor::grain::{GrainDirectory, GrainKey};
use erly_symbols::NodeName;

/// Number of virtual nodes placed on the 64-bit hash ring per cluster member.
pub const VNODES_PER_MEMBER: u16 = 128;

/// Incarnation-qualified member of the grain arbiter hash ring.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct RingMember {
    /// Erlang distribution node name (`name@host`).
    pub node: NodeName,
    /// Incarnation creation counter assigned by EPMD or the local distribution coordinator.
    pub creation: u32,
    /// Node-table slot index used by `GrainResidence` on the local VM.
    pub node_slot: u32,
}

impl RingMember {
    /// Construct an incarnation-qualified [`RingMember`].
    #[must_use]
    pub const fn new(node: NodeName, creation: u32, node_slot: u32) -> Self {
        Self {
            node,
            creation,
            node_slot,
        }
    }
}

impl PartialOrd for RingMember {
    fn partial_cmp(&self, other: &Self) -> Option<core::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for RingMember {
    fn cmp(&self, other: &Self) -> core::cmp::Ordering {
        self.node
            .cmp(&other.node)
            .then_with(|| self.creation.cmp(&other.creation))
            .then_with(|| self.node_slot.cmp(&other.node_slot))
    }
}

#[inline]
const fn splitmix64(mut x: u64) -> u64 {
    x = x.wrapping_add(0x9e37_79b9_7f4a_7c15);
    x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    x ^ (x >> 31)
}

#[inline]
fn hash_vnode(node: &NodeName, creation: u32, vnode: u16) -> u64 {
    const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
    const FNV_PRIME: u64 = 0x0100_0000_01b3;
    let mut h = FNV_OFFSET;
    for &b in node.as_str().as_bytes() {
        h ^= u64::from(b);
        h = h.wrapping_mul(FNV_PRIME);
    }
    h ^= 0xff;
    h = h.wrapping_mul(FNV_PRIME);
    for b in creation.to_le_bytes() {
        h ^= u64::from(b);
        h = h.wrapping_mul(FNV_PRIME);
    }
    for b in vnode.to_le_bytes() {
        h ^= u64::from(b);
        h = h.wrapping_mul(FNV_PRIME);
    }
    splitmix64(h)
}

/// Deterministic 64-bit digest over sorted `(NodeName, creation)` membership.
#[must_use]
pub fn compute_membership_digest(sorted_members: &[RingMember]) -> u64 {
    const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
    const FNV_PRIME: u64 = 0x0100_0000_01b3;
    let mut h = FNV_OFFSET;
    for m in sorted_members {
        for &b in m.node.as_str().as_bytes() {
            h ^= u64::from(b);
            h = h.wrapping_mul(FNV_PRIME);
        }
        h ^= 0xfe;
        h = h.wrapping_mul(FNV_PRIME);
        for b in m.creation.to_le_bytes() {
            h ^= u64::from(b);
            h = h.wrapping_mul(FNV_PRIME);
        }
    }
    splitmix64(h)
}

/// Deterministic 32-bit view fingerprint derived from sorted `(NodeName, creation)` membership.
#[must_use]
pub fn deterministic_view_epoch(members: &[RingMember]) -> u32 {
    let mut canonical = normalize_members(members.iter().cloned());
    canonical.shrink_to_fit();
    if canonical.is_empty() {
        return 0;
    }
    let digest = compute_membership_digest(&canonical);
    let folded = ((digest >> 32) as u32) ^ (digest as u32);
    folded.max(1)
}

fn normalize_members(iter: impl IntoIterator<Item = RingMember>) -> Vec<RingMember> {
    let mut list: Vec<RingMember> = iter.into_iter().collect();
    // Sort by node name, keeping the highest `creation` if duplicate `NodeName` entries
    // were supplied in one snapshot.
    list.sort_by(|a, b| {
        a.node
            .cmp(&b.node)
            .then_with(|| b.creation.cmp(&a.creation))
            .then_with(|| a.node_slot.cmp(&b.node_slot))
    });
    list.dedup_by(|b, a| a.node == b.node);
    list
}

/// 128-virtual-node consistent-hash ring keyed on `(NodeName, creation)` incarnations.
#[derive(Clone, Debug)]
pub struct ConsistentHashRing {
    members: Vec<RingMember>,
    points: Vec<(u64, usize)>,
    view_digest: u64,
    ring_view_epoch: u32,
}

impl ConsistentHashRing {
    /// Build an empty ring at view epoch `0`.
    #[must_use]
    pub const fn empty() -> Self {
        Self {
            members: Vec::new(),
            points: Vec::new(),
            view_digest: 0,
            ring_view_epoch: 0,
        }
    }

    /// Build a consistent-hash ring from `members` using a deterministic view epoch.
    #[must_use]
    pub fn from_members(members: impl IntoIterator<Item = RingMember>) -> Self {
        let sorted = normalize_members(members);
        if sorted.is_empty() {
            return Self::empty();
        }
        let digest = compute_membership_digest(&sorted);
        let folded = (((digest >> 32) as u32) ^ (digest as u32)).max(1);
        Self::build_sorted(sorted, digest, folded)
    }

    /// Build the next ring view after a membership change, strictly advancing `ring_view_epoch`
    /// for changes to the canonical `(NodeName, creation)` set. When the epoch is exhausted,
    /// keep the previous view. Slot changes refresh routing and retire the old directory slots
    /// at the same epoch.
    #[must_use]
    pub fn advance_from(
        &self,
        next_members: impl IntoIterator<Item = RingMember>,
    ) -> (Self, Vec<RingMember>) {
        self.try_advance(next_members)
            .unwrap_or_else(|| (self.clone(), Vec::new()))
    }

    pub(super) fn try_advance(
        &self,
        next_members: impl IntoIterator<Item = RingMember>,
    ) -> Option<(Self, Vec<RingMember>)> {
        let sorted = normalize_members(next_members);
        let same_incarnations = sorted.len() == self.members.len()
            && sorted
                .iter()
                .zip(&self.members)
                .all(|(next, old)| next.node == old.node && next.creation == old.creation);
        let next_epoch = if same_incarnations {
            self.ring_view_epoch
        } else {
            self.ring_view_epoch.checked_add(1)?
        };
        let departed: Vec<RingMember> = self
            .members
            .iter()
            .filter(|old| {
                sorted
                    .binary_search_by(|cur| cur.node.cmp(&old.node))
                    .map_or(true, |idx| &sorted[idx] != *old)
            })
            .cloned()
            .collect();

        if same_incarnations {
            return Some((
                Self {
                    members: sorted,
                    ..self.clone()
                },
                departed,
            ));
        }

        let next_digest = if sorted.is_empty() {
            0
        } else {
            compute_membership_digest(&sorted)
        };
        Some((
            Self::build_sorted(sorted, next_digest, next_epoch),
            departed,
        ))
    }

    fn build_sorted(sorted: Vec<RingMember>, view_digest: u64, ring_view_epoch: u32) -> Self {
        let mut points = Vec::with_capacity(sorted.len() * usize::from(VNODES_PER_MEMBER));
        for (member_idx, member) in sorted.iter().enumerate() {
            for vnode in 0..VNODES_PER_MEMBER {
                let token = hash_vnode(&member.node, member.creation, vnode);
                points.push((token, member_idx));
            }
        }
        points.sort_unstable_by(|(ta, ia), (tb, ib)| ta.cmp(tb).then_with(|| ia.cmp(ib)));
        Self {
            members: sorted,
            points,
            view_digest,
            ring_view_epoch,
        }
    }

    /// Current monotonic or deterministic ring view epoch.
    #[must_use]
    pub const fn ring_view_epoch(&self) -> u32 {
        self.ring_view_epoch
    }

    /// 64-bit membership digest over canonical `(NodeName, creation)` entries.
    #[must_use]
    pub const fn view_digest(&self) -> u64 {
        self.view_digest
    }

    /// Canonical sorted ring members.
    #[must_use]
    pub fn members(&self) -> &[RingMember] {
        &self.members
    }

    /// Total virtual-node points on the ring (`members.len() * 128`).
    #[must_use]
    pub fn vnode_count(&self) -> usize {
        self.points.len()
    }

    /// Returns `true` when the ring has no live members.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.members.is_empty()
    }

    /// Returns `true` if `(node, creation)` is a live incarnation in this ring view.
    #[must_use]
    pub fn contains_incarnation(&self, node: &NodeName, creation: u32) -> bool {
        self.members
            .binary_search_by(|m| m.node.cmp(node))
            .ok()
            .is_some_and(|idx| self.members[idx].creation == creation)
    }

    /// Returns `true` if `(node_slot, creation)` belongs to a live member in this ring view.
    #[must_use]
    pub fn contains_slot_incarnation(&self, node_slot: u32, creation: u32) -> bool {
        self.members
            .iter()
            .any(|m| m.node_slot == node_slot && m.creation == creation)
    }

    /// Resolve the authoritative **Arbiter** member for `key`.
    #[must_use]
    pub fn owner_for(&self, key: &GrainKey) -> Option<&RingMember> {
        if self.points.is_empty() {
            return None;
        }
        let token = splitmix64(key.stable_hash());
        let pos = self.points.partition_point(|(pt, _)| *pt < token);
        let (_, member_idx) = self.points[if pos < self.points.len() { pos } else { 0 }];
        self.members.get(member_idx)
    }

    /// Return up to `count` distinct clockwise ring owners for `key`.
    #[must_use]
    pub fn replica_owners(&self, key: &GrainKey, count: usize) -> Vec<&RingMember> {
        let cap = count.min(self.members.len());
        if cap == 0 || self.points.is_empty() {
            return Vec::new();
        }
        let token = splitmix64(key.stable_hash());
        let start = self.points.partition_point(|(pt, _)| *pt < token);
        let mut out: Vec<&RingMember> = Vec::with_capacity(cap);
        for offset in 0..self.points.len() {
            let (_, idx) = self.points[(start + offset) % self.points.len()];
            let candidate = &self.members[idx];
            if !out.iter().any(|existing| existing.node == candidate.node) {
                out.push(candidate);
                if out.len() == cap {
                    break;
                }
            }
        }
        out
    }

    /// Evict cached directory entries for departed, restarted, or reassigned slots.
    pub fn invalidate_departed_in_directory(
        &self,
        departed: &[RingMember],
        directory: &GrainDirectory,
    ) -> usize {
        let mut total = 0usize;
        for old in departed {
            total += directory.invalidate_node(old.node_slot, Some(old.creation));
        }
        total
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exhausted_epoch_does_not_publish_another_incarnation_view() {
        let name = NodeName::parse("grain@localhost").unwrap();
        let member = RingMember::new(name.clone(), 1, 1);
        let mut ring = ConsistentHashRing::from_members([member.clone()]);
        ring.ring_view_epoch = u32::MAX;
        let (next, departed) = ring.advance_from([RingMember::new(name, 2, 1)]);
        assert_eq!(next.members(), &[member]);
        assert_eq!(next.ring_view_epoch(), u32::MAX);
        assert!(departed.is_empty());
    }
}
