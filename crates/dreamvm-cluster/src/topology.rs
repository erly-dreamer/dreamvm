//! Cluster topology policy (`full_mesh` default vs `hub_tier` Core + Edge overlay)
//! and sans-I/O binary framing for 2-hop routed envelopes and membership gossip.

#![forbid(unsafe_code)]

use dreamvm_core_heap::etf_wire::ETF_VERSION_MAGIC;
use erly_symbols::NodeName;

/// Default number of `Core` uplinks maintained by each `Worker` edge node in `hub_tier` mode.
pub const DEFAULT_WORKER_FANOUT_K: usize = 2;

/// Distribution frame tag `[131, b'H', ...]` carrying `hub_tier` membership synchronization.
pub const DIST_HUB_META_TAG: u8 = b'H';

/// Distribution frame tag `[131, b'R', ...]` carrying a 2-hop `Worker -> Core -> Worker`
/// routed distribution frame without transit payload ETF decoding.
pub const DIST_HUB_ROUTE_TAG: u8 = b'R';

/// Maximum hop count permitted on a routed `DIST_HUB_ROUTE_TAG` envelope (`Worker -> Core -> Core -> Worker`).
pub const MAX_HUB_ROUTE_TTL: u8 = 2;
const MAX_HUB_MEMBERS: usize = 65_536;
const MAX_HUB_WORKER_OWNERS: usize = 131_072;

/// Role of a node inside a [`TopologyPolicy::HubTier`] cluster.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum HubRole {
    /// Core arbiter node participating in the `C * (C - 1) / 2` Core full mesh,
    /// accepting `Worker` edge connections, and relaying Worker-to-Worker frames.
    #[default]
    Core,
    /// Edge worker node maintaining persistent sockets only to up to `K` `Core` nodes
    /// (`O(N)` cluster-wide sockets instead of `O(N^2)`).
    Worker,
}

/// Cluster connection topology policy.
///
/// [`TopologyPolicy::FullMesh`] is the permanent default and preserves 100% stock
/// OTP `29.1.2` full-mesh semantics. [`TopologyPolicy::HubTier`] bounds edge socket
/// fan-out to `K` Core arbiters while preserving per-`(sender_pid, dst_node)` causal FIFO
/// across deterministic 2-hop `Worker -> Core -> Worker` relays. That FIFO holds while
/// a `Worker`'s connected `Core` set is stable; uplink churn can re-route a pair to a
/// different relay, and ordering across such transitions is not promised.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum TopologyPolicy {
    /// Standard OTP full-mesh connectivity (`N * (N - 1) / 2` sockets on demand).
    #[default]
    FullMesh,
    /// Tiered `Core` full-mesh + `Worker` edge spoke overlay (`O(N)` sockets).
    HubTier {
        /// Whether this node acts as a `Core` arbiter or an edge `Worker`.
        role: HubRole,
        /// Declared `Core` arbiter node names.
        core_nodes: Vec<NodeName>,
        /// Maximum number of persistent `Core` uplinks maintained by a `Worker`.
        /// Constructors normalize values below `1` to `1`, and uplink selection
        /// clamps again, so a raw value below `1` behaves as `1`.
        worker_fanout_k: usize,
    },
}

impl TopologyPolicy {
    /// Standard OTP full-mesh policy (the permanent default).
    #[must_use]
    pub const fn full_mesh() -> Self {
        Self::FullMesh
    }

    /// Tiered `hub_tier` configuration for a `Core` arbiter node.
    #[must_use]
    pub fn hub_core(core_nodes: impl IntoIterator<Item = NodeName>) -> Self {
        let mut cores: Vec<NodeName> = core_nodes.into_iter().collect();
        cores.sort();
        cores.dedup();
        Self::HubTier {
            role: HubRole::Core,
            core_nodes: cores,
            worker_fanout_k: DEFAULT_WORKER_FANOUT_K,
        }
    }

    /// Tiered `hub_tier` configuration for a `Worker` edge node connecting to up to
    /// `worker_fanout_k` (`>= 1`) `Core` nodes.
    #[must_use]
    pub fn hub_worker(
        core_nodes: impl IntoIterator<Item = NodeName>,
        worker_fanout_k: usize,
    ) -> Self {
        let mut cores: Vec<NodeName> = core_nodes.into_iter().collect();
        cores.sort();
        cores.dedup();
        Self::HubTier {
            role: HubRole::Worker,
            core_nodes: cores,
            worker_fanout_k: worker_fanout_k.max(1),
        }
    }

    /// Returns `true` when this policy is [`Self::HubTier`].
    #[must_use]
    pub const fn is_hub_tier(&self) -> bool {
        matches!(self, Self::HubTier { .. })
    }

    /// Returns `true` when `peer` is a declared `Core` node in [`Self::HubTier`].
    #[must_use]
    pub fn is_core_node(&self, peer: &NodeName) -> bool {
        match self {
            Self::FullMesh => false,
            Self::HubTier { core_nodes, .. } => core_nodes.iter().any(|c| c == peer),
        }
    }

    /// Returns `true` when this node is a `HubRole::Worker` and `peer` is another `Worker`
    /// (i.e. NOT one of the configured `core_nodes`), so traffic to `peer` must route via a
    /// `Core` relay rather than dialing a direct Worker-to-Worker socket.
    #[must_use]
    pub fn should_route_via_core(&self, local: &NodeName, peer: &NodeName) -> bool {
        match self {
            Self::FullMesh => false,
            Self::HubTier {
                role: HubRole::Core,
                ..
            } => false,
            Self::HubTier {
                role: HubRole::Worker,
                core_nodes,
                ..
            } => peer != local && !core_nodes.iter().any(|c| c == peer),
        }
    }
}

/// Deterministically selects up to `fanout_k` distinct `Core` nodes for `worker_name`
/// so a large worker fleet spreads uplinks evenly across all declared `Core` arbiters.
#[must_use]
pub fn select_worker_core_uplinks(
    worker_name: &NodeName,
    core_nodes: &[NodeName],
    fanout_k: usize,
) -> Vec<NodeName> {
    let mut sorted: Vec<NodeName> = core_nodes
        .iter()
        .filter(|&c| c != worker_name)
        .cloned()
        .collect();
    sorted.sort();
    sorted.dedup();
    let k = fanout_k.max(1).min(sorted.len());
    if k == sorted.len() {
        return sorted;
    }
    let start = (fnv1a64(worker_name.as_str().as_bytes()) as usize) % sorted.len();
    let mut out = Vec::with_capacity(k);
    for offset in 0..k {
        if let Some(node) = sorted.get((start + offset) % sorted.len()) {
            out.push(node.clone());
        }
    }
    out
}

/// Deterministically selects one connected `Core` relay for `(sender_key, dst_node)`.
///
/// Within a stable `connected_cores` slice (sorted by `NodeName`), every frame from the
/// same `(sender_key, dst_node)` pair hashes to the exact same `Core` relay, preserving
/// strict per-`(sender_pid, dst)` causal FIFO across the 2-hop relay.
#[must_use]
pub fn select_hub_relay<'a>(
    sender_key: u64,
    dst_node: &NodeName,
    connected_cores: &'a [NodeName],
) -> Option<&'a NodeName> {
    if connected_cores.is_empty() {
        return None;
    }
    let dst_hash = fnv1a64(dst_node.as_str().as_bytes());
    let mixed = splitmix64(sender_key ^ dst_hash.rotate_left(17));
    connected_cores.get((mixed as usize) % connected_cores.len())
}

/// Decoded view over a `[131, b'R', ...]` routed hub envelope.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HubRoutedEnvelope<'a> {
    /// Remaining relay hops, from zero through [`MAX_HUB_ROUTE_TTL`].
    pub ttl: u8,
    /// Originating node name (`"name@host"`) as declared on the wire. Decoding
    /// validates only its extent and UTF-8; the receiving connection
    /// authenticates it against its physical peer or topology policy before
    /// trusting it.
    pub src_node: &'a str,
    /// Originating node incarnation `creation` (`1..`).
    pub src_creation: u32,
    /// Final destination node name (`"name@host"`).
    pub dst_node: &'a str,
    /// Per-sender causal FIFO key (`sender_pid.0` or `0` for anonymous).
    pub sender_key: u64,
    /// Inner distribution frame body (`[131, 'D'|'E'|'F', ...]`, without 4-byte length prefix).
    pub inner_frame: &'a [u8],
}

/// Wraps an inner distribution frame body (`[131, 'D'|'E'|'F', ...]`) into a body-only
/// `[131, 'R', ...]` routed hub frame carrying the sender's `src_creation`.
/// Returns `None` for empty inner bodies or a hop count above [`MAX_HUB_ROUTE_TTL`].
#[must_use]
pub fn encode_hub_routed_body(
    ttl: u8,
    src_node: &str,
    src_creation: u32,
    dst_node: &str,
    sender_key: u64,
    inner_frame: &[u8],
) -> Option<Vec<u8>> {
    if ttl > MAX_HUB_ROUTE_TTL || inner_frame.is_empty() {
        return None;
    }
    let src_b = src_node.as_bytes();
    let dst_b = dst_node.as_bytes();
    let src_len = u16::try_from(src_b.len()).ok()?;
    let dst_len = u16::try_from(dst_b.len()).ok()?;
    let total = 3usize
        .checked_add(2)?
        .checked_add(src_b.len())?
        .checked_add(4)?
        .checked_add(2)?
        .checked_add(dst_b.len())?
        .checked_add(8)?
        .checked_add(inner_frame.len())?;
    let mut out = Vec::with_capacity(total);
    out.push(ETF_VERSION_MAGIC);
    out.push(DIST_HUB_ROUTE_TAG);
    out.push(ttl);
    out.extend_from_slice(&src_len.to_be_bytes());
    out.extend_from_slice(src_b);
    out.extend_from_slice(&src_creation.to_be_bytes());
    out.extend_from_slice(&dst_len.to_be_bytes());
    out.extend_from_slice(dst_b);
    out.extend_from_slice(&sender_key.to_be_bytes());
    out.extend_from_slice(inner_frame);
    Some(out)
}

/// Copies an already-encoded routed body and decrements its hop count without decoding
/// the inner frame. Returns `None` for an exhausted or out-of-range count.
#[must_use]
pub fn decrement_hub_routed_body_ttl(routed_body: &[u8]) -> Option<Vec<u8>> {
    if routed_body.len() < 20
        || routed_body.first().copied() != Some(ETF_VERSION_MAGIC)
        || routed_body.get(1).copied() != Some(DIST_HUB_ROUTE_TAG)
    {
        return None;
    }
    let ttl = *routed_body.get(2)?;
    if ttl == 0 || ttl > MAX_HUB_ROUTE_TTL {
        return None;
    }
    let mut forwarded = routed_body.to_vec();
    forwarded[2] = ttl - 1;
    Some(forwarded)
}

/// Parses a `[131, b'R', ...]` frame body (without the 4-byte wire length prefix).
#[must_use]
pub fn decode_hub_routed_body(body: &[u8]) -> Option<HubRoutedEnvelope<'_>> {
    let (&[ver, tag, ttl], rest) = body.split_first_chunk::<3>()?;
    if ver != ETF_VERSION_MAGIC || tag != DIST_HUB_ROUTE_TAG || ttl > MAX_HUB_ROUTE_TTL {
        return None;
    }
    let (src_len_b, rest) = rest.split_first_chunk::<2>()?;
    let src_len = u16::from_be_bytes(*src_len_b) as usize;
    let (src_raw, rest) = rest.split_at_checked(src_len)?;
    let src_node = core::str::from_utf8(src_raw).ok()?;

    let (src_cr_b, rest) = rest.split_first_chunk::<4>()?;
    let src_creation = u32::from_be_bytes(*src_cr_b);

    let (dst_len_b, rest) = rest.split_first_chunk::<2>()?;
    let dst_len = u16::from_be_bytes(*dst_len_b) as usize;
    let (dst_raw, rest) = rest.split_at_checked(dst_len)?;
    let dst_node = core::str::from_utf8(dst_raw).ok()?;

    let (key_b, inner_frame) = rest.split_first_chunk::<8>()?;
    if inner_frame.is_empty() {
        return None;
    }
    Some(HubRoutedEnvelope {
        ttl,
        src_node,
        src_creation,
        dst_node,
        sender_key: u64::from_be_bytes(*key_b),
        inner_frame,
    })
}

/// Encodes a full-snapshot `DIST_HUB_META_TAG` (`[131, b'H', 1, epoch: u64 BE, count: u32 BE, ...]`)
/// frame body advertising all known live cluster members and each Core's attached Workers.
/// Returns `None` above 65,536 members or 131,072 ownership entries.
#[must_use]
pub fn encode_hub_membership_body(
    epoch: u64,
    members: &[NodeName],
    worker_owners: &[(NodeName, NodeName)],
) -> Option<Vec<u8>> {
    if members.len() > MAX_HUB_MEMBERS || worker_owners.len() > MAX_HUB_WORKER_OWNERS {
        return None;
    }
    let count = u32::try_from(members.len()).ok()?;
    let owners_count = u32::try_from(worker_owners.len()).ok()?;
    let mut out = Vec::with_capacity(19 + members.len() * 24 + worker_owners.len() * 40);
    out.push(ETF_VERSION_MAGIC);
    out.push(DIST_HUB_META_TAG);
    out.push(1); // v1 membership snapshot
    out.extend_from_slice(&epoch.to_be_bytes());
    out.extend_from_slice(&count.to_be_bytes());
    for member in members {
        let b = member.as_str().as_bytes();
        let len = u16::try_from(b.len()).ok()?;
        out.extend_from_slice(&len.to_be_bytes());
        out.extend_from_slice(b);
    }
    out.extend_from_slice(&owners_count.to_be_bytes());
    for (worker, core) in worker_owners {
        let wb = worker.as_str().as_bytes();
        let cb = core.as_str().as_bytes();
        let wlen = u16::try_from(wb.len()).ok()?;
        let clen = u16::try_from(cb.len()).ok()?;
        out.extend_from_slice(&wlen.to_be_bytes());
        out.extend_from_slice(wb);
        out.extend_from_slice(&clen.to_be_bytes());
        out.extend_from_slice(cb);
    }
    Some(out)
}

/// Decoded `DIST_HUB_META_TAG` membership snapshot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HubMembershipSnapshot {
    /// Monotonic sender membership epoch.
    pub epoch: u64,
    /// Full set of live cluster member names.
    pub members: Vec<NodeName>,
    /// `(worker_node, attached_core_node)` directory entries for multi-core relay routing.
    pub worker_owners: Vec<(NodeName, NodeName)>,
}

/// Parses one complete v1 membership body, including its worker-owner count.
#[must_use]
pub fn decode_hub_membership_body(body: &[u8]) -> Option<HubMembershipSnapshot> {
    let (&[ver, tag, kind], rest) = body.split_first_chunk::<3>()?;
    if ver != ETF_VERSION_MAGIC || tag != DIST_HUB_META_TAG || kind != 1 {
        return None;
    }
    let (epoch_b, rest) = rest.split_first_chunk::<8>()?;
    let epoch = u64::from_be_bytes(*epoch_b);
    let (cnt_b, mut cur) = rest.split_first_chunk::<4>()?;
    let count = u32::from_be_bytes(*cnt_b) as usize;
    if count > MAX_HUB_MEMBERS {
        return None;
    }
    let mut members = Vec::with_capacity(count.min(256));
    for _ in 0..count {
        let (len_b, next) = cur.split_first_chunk::<2>()?;
        let len = u16::from_be_bytes(*len_b) as usize;
        let (raw, next2) = next.split_at_checked(len)?;
        cur = next2;
        let name = NodeName::parse(core::str::from_utf8(raw).ok()?).ok()?;
        members.push(name);
    }
    let (ocnt_b, mut ocur) = cur.split_first_chunk::<4>()?;
    let ocount = u32::from_be_bytes(*ocnt_b) as usize;
    if ocount > MAX_HUB_WORKER_OWNERS {
        return None;
    }
    let mut worker_owners = Vec::with_capacity(ocount.min(256));
    for _ in 0..ocount {
        let (wlen_b, n1) = ocur.split_first_chunk::<2>()?;
        let wlen = u16::from_be_bytes(*wlen_b) as usize;
        let (wraw, n2) = n1.split_at_checked(wlen)?;
        let (clen_b, n3) = n2.split_first_chunk::<2>()?;
        let clen = u16::from_be_bytes(*clen_b) as usize;
        let (craw, n4) = n3.split_at_checked(clen)?;
        ocur = n4;
        let wname = NodeName::parse(core::str::from_utf8(wraw).ok()?).ok()?;
        let cname = NodeName::parse(core::str::from_utf8(craw).ok()?).ok()?;
        worker_owners.push((wname, cname));
    }
    if !ocur.is_empty() {
        return None;
    }
    Some(HubMembershipSnapshot {
        epoch,
        members,
        worker_owners,
    })
}

/// Stable FNV-1a 64-bit hash used to key originating node names in `hub_tier` relays.
#[inline]
#[must_use]
pub fn hub_node_hash(bytes: &[u8]) -> u64 {
    fnv1a64(bytes)
}

#[inline]
pub(crate) fn fnv1a64(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h
}

#[inline]
pub(crate) const fn splitmix64(mut x: u64) -> u64 {
    x = x.wrapping_add(0x9e37_79b9_7f4a_7c15);
    x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    x ^ (x >> 31)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn membership_requires_the_complete_owner_section() {
        let node = NodeName::parse("core@localhost").unwrap();
        let body = encode_hub_membership_body(1, &[node], &[]).unwrap();
        for missing in 1..=4 {
            assert!(decode_hub_membership_body(&body[..body.len() - missing]).is_none());
        }
        assert!(decode_hub_membership_body(&body).is_some());
        let mut trailing = body;
        trailing.push(0);
        assert!(decode_hub_membership_body(&trailing).is_none());
    }

    #[test]
    fn membership_encoder_applies_receiver_count_limits() {
        let node = NodeName::parse("core@localhost").unwrap();
        let members = vec![node.clone(); 65_537];
        assert!(encode_hub_membership_body(1, &members, &[]).is_none());
        let owners = vec![(node.clone(), node); 131_073];
        assert!(encode_hub_membership_body(1, &[], &owners).is_none());
    }

    #[test]
    fn routed_envelope_requires_an_inner_frame() {
        assert!(encode_hub_routed_body(0, "a@host", 1, "b@host", 0, &[]).is_none());
    }

    #[test]
    fn routed_envelope_bounds_relay_hops_and_delivers_at_zero() {
        let encode = |ttl| encode_hub_routed_body(ttl, "a@host", 1, "b@host", 0, &[131]);
        assert!(encode(MAX_HUB_ROUTE_TTL + 1).is_none());
        let mut body = encode(MAX_HUB_ROUTE_TTL).unwrap();
        body[2] += 1;
        assert!(decode_hub_routed_body(&body).is_none());
        assert!(decrement_hub_routed_body_ttl(&body).is_none());
        let final_hop = decrement_hub_routed_body_ttl(&encode(1).unwrap()).unwrap();
        assert_eq!(decode_hub_routed_body(&final_hop).unwrap().ttl, 0);
        assert!(decrement_hub_routed_body_ttl(&final_hop).is_none());
    }
}
