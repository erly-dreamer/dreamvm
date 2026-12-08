//! Cluster grain coordinator: 1-RTT failover residence probing, majority-quorum
//! `lease_ttl` read/write fencing, `Availability` minority branching, and
//! zero-drop `ForwardingBuffer` -> `HandoffFlushed` live teleportation.

#![forbid(unsafe_code)]

use core::sync::atomic::{AtomicU64, Ordering};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use dreamvm_core_actor::grain::{
    ActivationSemaphore, ArbiterActivationResult, ArbiterShard, DEFAULT_LEASE_TTL,
    DEFAULT_MAX_CONCURRENT_ACTIVATIONS, ForwarderReply, GrainDirectory, GrainEpoch, GrainError,
    GrainKey, GrainOptions, GrainResidence, GrainStorageAdapter, HandoffTargetBuffer,
    MIN_LEASE_TTL, PartitionPolicy, QuorumLease, SharedClusterView,
};
use dreamvm_core_word::RawWord;
use erly_symbols::{Atom, NodeName};

use super::protocol::{
    ClusterGrainResidence, GrainCacheHint, GrainProbeReq, GrainProbeResp, HandoffFrame, HandoffId,
    LeaseHeartbeatAck, LeaseHeartbeatReq, ReassembledTeleportState, TeleportReassembler,
};
use super::ring::{ConsistentHashRing, RingMember};

/// Reassembled teleported grain state paired with causal FIFO envelopes released on `HandoffFlushed`.
pub type CompletedHandoffOutput = (ReassembledTeleportState, Vec<Vec<u8>>);

/// Execution placement verdict returned by [`ClusterGrainCoordinator::check_turn_admission`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TurnExecutionMode {
    /// Primary timeline execution (majority quorum holds, or single-node cluster).
    Primary,
    /// Minority-partition execution under `PartitionPolicy::Availability`; the host's
    /// sharded slot table owns the active `BranchState` and per-key branch write lock.
    MinorityBranch,
}

/// Result of resolving a grain across a 1-RTT Arbiter failover probe.
#[derive(Clone, Debug)]
pub enum FailoverResolveOutcome {
    /// Adopted an already-live grain discovered on a surviving peer in 1 RTT without restarting it.
    AdoptedExisting(ClusterGrainResidence),
    /// Activated a fresh incarnation on the Arbiter (`fence_bump_and_load` or volatile epoch).
    ActivatedNew(ArbiterActivationResult),
}

/// Destination-side live handoff receiver pairing [`TeleportReassembler`] with
/// [`HandoffTargetBuffer`] until [`HandoffFrame::HandoffFlushed`] arrives.
#[derive(Debug)]
pub struct TargetHandoffSession {
    reassembler: Option<TeleportReassembler>,
    completed_state: Option<ReassembledTeleportState>,
    barrier: HandoffTargetBuffer<Vec<u8>>,
    expected_handoff_id: HandoffId,
    streamed_count: u64,
}

impl TargetHandoffSession {
    /// Begin a destination handoff session from [`HandoffFrame::BeginHandoff`].
    ///
    /// # Errors
    ///
    /// Returns [`GrainError`] if `begin_frame` is not a valid `BeginHandoff` header or carries
    /// inconsistent epoch/chunk bounds.
    pub fn begin(begin_frame: &HandoffFrame) -> Result<Self, GrainError> {
        let reassembler = TeleportReassembler::begin(begin_frame)?;
        let HandoffFrame::BeginHandoff {
            handoff_id,
            total_chunks,
            ..
        } = begin_frame
        else {
            return Err(GrainError::HandoffFailed(
                "expected BeginHandoff frame".into(),
            ));
        };
        let (reassembler, completed_state) = if *total_chunks == 0 {
            (None, Some(reassembler.finish_state()?))
        } else {
            (Some(reassembler), None)
        };
        Ok(Self {
            reassembler,
            completed_state,
            barrier: HandoffTargetBuffer::new(),
            expected_handoff_id: handoff_id.clone(),
            streamed_count: 0,
        })
    }

    /// Number of [`HandoffFrame::ForwardedEnvelope`] frames received so far.
    #[must_use]
    pub const fn streamed_count(&self) -> u64 {
        self.streamed_count
    }

    /// Apply the next [`HandoffFrame`], up to [`HandoffFrame::HandoffFlushed`]. That one
    /// returns `Some((reassembled_state, ordered_envelopes))` in strict causal FIFO order.
    ///
    /// # Errors
    ///
    /// Returns [`GrainError`] on mismatched `handoff_id`, out-of-bounds chunks, out-of-order
    /// `ForwardedEnvelope` sequence numbers, premature `HandoffFlushed`, or a frame that
    /// belongs after it. An error ends
    /// the transfer: discard the session rather than feeding it further frames.
    pub fn accept_frame(
        &mut self,
        frame: HandoffFrame,
    ) -> Result<Option<CompletedHandoffOutput>, GrainError> {
        match frame {
            HandoffFrame::BeginHandoff { .. } => Err(GrainError::HandoffFailed(
                "duplicate BeginHandoff on active TargetHandoffSession".into(),
            )),
            HandoffFrame::StateChunk {
                handoff_id,
                chunk_idx,
                data,
            } => {
                let mut reasm = self.reassembler.take().ok_or_else(|| {
                    GrainError::HandoffFailed(
                        "unexpected StateChunk after state reassembly completed".into(),
                    )
                })?;
                if reasm.push_chunk(&handoff_id, chunk_idx, data)? {
                    let finished = reasm.finish_state()?;
                    self.completed_state = Some(finished);
                } else {
                    self.reassembler = Some(reasm);
                }
                Ok(None)
            }
            HandoffFrame::ForwardedEnvelope {
                handoff_id,
                seq,
                envelope_bytes,
            } => {
                if handoff_id != self.expected_handoff_id {
                    return Err(GrainError::HandoffFailed(format!(
                        "mismatched handoff_id on ForwardedEnvelope: expected {}, got {handoff_id}",
                        self.expected_handoff_id
                    )));
                }
                if seq != self.streamed_count {
                    return Err(GrainError::HandoffFailed(format!(
                        "out-of-order ForwardedEnvelope seq {seq}, expected {}",
                        self.streamed_count
                    )));
                }
                self.streamed_count += 1;
                self.barrier.receive_pre_handoff(envelope_bytes);
                Ok(None)
            }
            HandoffFrame::HandoffFlushed {
                handoff_id,
                forwarded_count,
                ..
            } => {
                if handoff_id != self.expected_handoff_id {
                    return Err(GrainError::HandoffFailed(format!(
                        "mismatched handoff_id on HandoffFlushed: expected {}, got {handoff_id}",
                        self.expected_handoff_id
                    )));
                }
                if forwarded_count != self.streamed_count {
                    return Err(GrainError::HandoffFailed(format!(
                        "HandoffFlushed expected {forwarded_count} forwarded envelopes, received {}",
                        self.streamed_count
                    )));
                }
                let state = self.completed_state.take().ok_or_else(|| {
                    GrainError::HandoffFailed(
                        "HandoffFlushed arrived before state chunks completed".into(),
                    )
                })?;
                let ordered = self.barrier.mark_handoff_flushed();
                Ok(Some((state, ordered)))
            }
            HandoffFrame::TailComplete { .. } | HandoffFrame::AbortHandoff { .. } => Err(
                GrainError::HandoffFailed("handoff ended before HandoffFlushed".into()),
            ),
        }
    }
}

/// A membership observation in progress, numbered by when it started. See
/// [`ClusterGrainCoordinator::begin_membership_refresh`].
#[derive(Debug)]
pub struct MembershipRefresh(u64);

/// The latest heartbeat round.
#[derive(Debug)]
struct LeaseRound {
    /// Send time the acknowledgements echo, distinct for every round.
    sent_at: u64,
    /// When the round started, from which it renews the lease.
    started: u64,
    /// Local view the round started in, until it has renewed the lease.
    view: Option<u32>,
}

/// Per-node distributed grain coordinator managing the `(NodeName, creation)` ring,
/// majority-quorum `lease_ttl` fencing, `Availability` minority branches, 1-RTT failover
/// probes, cache hints, and live handoffs.
#[derive(Debug)]
pub struct ClusterGrainCoordinator {
    local_member: RingMember,
    configured_voters: HashSet<NodeName>,
    /// The ring the arbiter publishes. This lock orders membership changes, lease rounds and
    /// turn admission.
    ring: Mutex<Arc<ConsistentHashRing>>,
    /// Read and written under the ring lock, so a round cannot cross a membership change.
    lease_round: Mutex<Option<LeaseRound>>,
    refreshes_started: AtomicU64,
    /// The latest refresh applied. Written under the ring lock.
    refresh_applied: AtomicU64,
    /// The directory slot of every node name seen. Nodes report a hash of their name, so two
    /// may report the same slot; the one seen later gets another here.
    slots: Mutex<HashMap<NodeName, u32>>,
    lease_ttl_ms: AtomicU64,
    directory: Arc<GrainDirectory>,
    quorum: Arc<QuorumLease>,
    semaphore: Arc<ActivationSemaphore>,
    arbiter: ArbiterShard<ConsistentHashRing>,
    next_id: AtomicU64,
    /// Incremented whenever this node regains majority quorum after a partition lapse, so the
    /// host's slot table starts fresh minority branches on the next partition.
    partition_generation: AtomicU64,
    evicted_zombies: AtomicU64,
}

impl ClusterGrainCoordinator {
    /// Construct a coordinator for `local_member` with `configured_voters` and initial `now_ms`.
    #[must_use]
    pub fn new(
        local_member: RingMember,
        configured_voters: impl IntoIterator<Item = NodeName>,
        now_ms: u64,
    ) -> Self {
        let view = SharedClusterView::default();
        let directory = Arc::new(GrainDirectory::new());
        let quorum = Arc::new(QuorumLease::new(1, 1, now_ms));
        let semaphore = Arc::new(ActivationSemaphore::new(DEFAULT_MAX_CONCURRENT_ACTIVATIONS));
        Self::with_shared_state(
            local_member,
            configured_voters,
            now_ms,
            view,
            directory,
            quorum,
            semaphore,
        )
    }

    /// Construct a coordinator publishing its ring in `view`, where the host's own
    /// [`ArbiterShard`] reads it, and sharing the host's [`GrainDirectory`],
    /// [`QuorumLease`] and [`ActivationSemaphore`]. With several voters the lease starts
    /// expired, until [`Self::record_lease_acks`] hears from a majority.
    #[must_use]
    pub fn with_shared_state(
        local_member: RingMember,
        configured_voters: impl IntoIterator<Item = NodeName>,
        now_ms: u64,
        view: SharedClusterView<ConsistentHashRing>,
        directory: Arc<GrainDirectory>,
        quorum: Arc<QuorumLease>,
        semaphore: Arc<ActivationSemaphore>,
    ) -> Self {
        let mut voters: HashSet<NodeName> = configured_voters.into_iter().collect();
        voters.insert(local_member.node.clone());
        let voter_count = u32::try_from(voters.len()).unwrap_or(u32::MAX).max(1);
        let initial_ring = Arc::new(ConsistentHashRing::from_members([local_member.clone()]));
        let initial_view = initial_ring.ring_view_epoch();
        quorum.set_voters(voter_count, 1);
        if voter_count <= 1 {
            quorum.renew(1, now_ms);
        }
        let slots = HashMap::from([(local_member.node.clone(), local_member.node_slot)]);
        let arbiter = ArbiterShard::with_cluster_view(
            view,
            Arc::clone(&directory),
            Arc::clone(&quorum),
            Arc::clone(&semaphore),
        );
        arbiter.publish_cluster_view(Arc::clone(&initial_ring), initial_view);
        Self {
            local_member,
            configured_voters: voters,
            ring: Mutex::new(initial_ring),
            lease_round: Mutex::new(None),
            refreshes_started: AtomicU64::new(0),
            refresh_applied: AtomicU64::new(0),
            slots: Mutex::new(slots),
            lease_ttl_ms: AtomicU64::new(
                u64::try_from(DEFAULT_LEASE_TTL.as_millis()).unwrap_or(u64::MAX),
            ),
            directory,
            quorum,
            semaphore,
            arbiter,
            next_id: AtomicU64::new(1),
            partition_generation: AtomicU64::new(0),
            evicted_zombies: AtomicU64::new(0),
        }
    }

    /// Local `(NodeName, creation, node_slot)` member identity.
    #[must_use]
    pub const fn local_member(&self) -> &RingMember {
        &self.local_member
    }

    /// Shared lock-striped [`GrainDirectory`] residence cache.
    #[must_use]
    pub fn directory(&self) -> &Arc<GrainDirectory> {
        &self.directory
    }

    /// Shared [`QuorumLease`] state.
    #[must_use]
    pub fn quorum(&self) -> &Arc<QuorumLease> {
        &self.quorum
    }

    /// Configured quorum lease TTL used to detect expired leases on
    /// `PartitionPolicy::Availability` turns. Defaults to [`DEFAULT_LEASE_TTL`].
    #[must_use]
    pub fn lease_ttl(&self) -> Duration {
        Duration::from_millis(self.lease_ttl_ms.load(Ordering::Acquire))
    }

    /// Configure the quorum lease TTL used by `PartitionPolicy::Availability` turn admission.
    pub fn set_lease_ttl(&self, lease_ttl: Duration) {
        let ttl_ms = u64::try_from(lease_ttl.as_millis()).unwrap_or(u64::MAX);
        self.lease_ttl_ms.store(ttl_ms, Ordering::Release);
    }

    /// Shared [`ActivationSemaphore`].
    #[must_use]
    pub fn semaphore(&self) -> &Arc<ActivationSemaphore> {
        &self.semaphore
    }

    /// Snapshot the current [`ConsistentHashRing`].
    #[must_use]
    pub fn current_ring(&self) -> Arc<ConsistentHashRing> {
        Arc::clone(&self.arbiter.cluster_view().ring)
    }

    /// The slot this node's directory uses for `node`, which reported `reported`: that slot,
    /// unless another node already has it.
    fn slot_for(&self, node: &NodeName, reported: u32) -> u32 {
        let mut slots = self.slots.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(slot) = slots.get(node) {
            return *slot;
        }
        let mut slot = reported;
        while slots.values().any(|taken| *taken == slot) {
            slot = slot.wrapping_add(1).max(1);
        }
        slots.insert(node.clone(), slot);
        slot
    }

    /// `residence`, as another node described it, with the slot this node's directory uses
    /// for the node that hosts it.
    #[must_use]
    pub fn localize(&self, residence: ClusterGrainResidence) -> ClusterGrainResidence {
        ClusterGrainResidence {
            node_slot: self.slot_for(&residence.node, residence.node_slot),
            ..residence
        }
    }

    /// [`Self::localize`] for a cache hint.
    #[must_use]
    pub fn localize_hint(&self, mut hint: GrainCacheHint) -> GrainCacheHint {
        if let GrainCacheHint::GrainMoved {
            new_node,
            new_node_slot,
            ..
        } = &mut hint
        {
            *new_node_slot = self.slot_for(new_node, *new_node_slot);
        }
        hint
    }

    /// Current `ring_view_epoch`.
    #[must_use]
    pub fn ring_view_epoch(&self) -> u32 {
        self.arbiter.ring_view_epoch()
    }

    /// Monotonic counter incremented each time this node regains majority quorum after a
    /// partition lapse. Used by the host slot table to rotate minority branches across
    /// distinct partitions.
    #[must_use]
    pub fn partition_generation(&self) -> u64 {
        self.partition_generation.load(Ordering::Acquire)
    }

    /// Number of local zombie grains evicted due to lease expiry or stale epochs.
    #[must_use]
    pub fn evicted_zombie_count(&self) -> u64 {
        self.evicted_zombies.load(Ordering::Acquire)
    }

    /// Start observing the cluster's membership. Call this before asking the peers, and
    /// [`Self::apply_membership`] with their answers.
    #[must_use]
    pub fn begin_membership_refresh(&self) -> MembershipRefresh {
        MembershipRefresh(self.refreshes_started.fetch_add(1, Ordering::AcqRel) + 1)
    }

    /// Start and apply a membership observation in one step.
    pub fn update_membership(&self, live_members: impl IntoIterator<Item = RingMember>) -> u32 {
        let refresh = self.begin_membership_refresh();
        self.apply_membership(refresh, live_members)
    }

    /// Publish the members `refresh` found live, and return the current view epoch. Members
    /// found by a refresh that started before the last one applied are out of date and
    /// change nothing.
    ///
    /// Automatically advances `ring_view_epoch` (including when a peer restarts under the same
    /// `NodeName` with a new `creation`), evicts departed/restarted incarnations from the local
    /// `GrainDirectory`, and updates voter counts. Finding the members does not renew the
    /// quorum lease, which takes a heartbeat round; finding no majority ends it.
    /// If a changed incarnation set cannot advance the epoch, the previous view stays published
    /// and loses its quorum.
    pub fn apply_membership(
        &self,
        refresh: MembershipRefresh,
        live_members: impl IntoIterator<Item = RingMember>,
    ) -> u32 {
        let mut members: Vec<RingMember> = live_members
            .into_iter()
            .map(|member| RingMember {
                node_slot: self.slot_for(&member.node, member.node_slot),
                ..member
            })
            .collect();
        if !members
            .iter()
            .any(|m| m.node == self.local_member.node && m.creation == self.local_member.creation)
        {
            members.push(self.local_member.clone());
        }

        let mut ring = self.ring.lock().unwrap_or_else(PoisonError::into_inner);
        if refresh.0 < self.refresh_applied.load(Ordering::Acquire) {
            return ring.ring_view_epoch();
        }
        self.refresh_applied.store(refresh.0, Ordering::Release);
        let configured_count = u32::try_from(self.configured_voters.len()).unwrap_or(u32::MAX);
        let Some((next_ring, departed)) = ring.try_advance(members) else {
            // The view keeps its epoch, so an outstanding round would still match it.
            if let Some(round) = self
                .lease_round
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .as_mut()
            {
                round.view = None;
            }
            self.quorum.set_voters(configured_count, 0);
            return ring.ring_view_epoch();
        };
        let live_voters = next_ring
            .members()
            .iter()
            .filter(|m| self.configured_voters.contains(&m.node))
            .count() as u32;
        next_ring.invalidate_departed_in_directory(&departed, &self.directory);
        self.quorum.set_voters(configured_count, live_voters);
        let epoch = next_ring.ring_view_epoch();
        *ring = Arc::new(next_ring);
        self.arbiter.publish_cluster_view(Arc::clone(&ring), epoch);
        epoch
    }

    /// Build a [`LeaseHeartbeatReq`] to send to every connected cluster member at `now_ms`, naming
    /// the store of each durable grain type this node hosts. This starts a renewal round and
    /// ends the previous one.
    #[must_use]
    pub fn build_lease_heartbeat(
        &self,
        now_ms: u64,
        durable_stores: Vec<(Atom, u128)>,
    ) -> LeaseHeartbeatReq {
        let ring = self.ring.lock().unwrap_or_else(PoisonError::into_inner);
        let epoch = ring.ring_view_epoch();
        let mut round = self
            .lease_round
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let sent_at = round
            .as_ref()
            .map_or(now_ms, |last| now_ms.max(last.sent_at.saturating_add(1)));
        *round = Some(LeaseRound {
            sent_at,
            started: now_ms,
            view: (epoch != u32::MAX || self.quorum.has_quorum()).then_some(epoch),
        });
        LeaseHeartbeatReq {
            from_node: self.local_member.node.clone(),
            from_creation: self.local_member.creation,
            ring_view_epoch: epoch,
            sent_at_ms: sent_at,
            durable_stores,
        }
    }

    /// Respond to an inbound [`LeaseHeartbeatReq`] if `local_member` is a configured voter,
    /// naming the store of each durable grain type this node hosts.
    #[must_use]
    pub fn handle_lease_heartbeat(
        &self,
        req: &LeaseHeartbeatReq,
        durable_stores: Vec<(Atom, u128)>,
    ) -> Option<LeaseHeartbeatAck> {
        if !self.configured_voters.contains(&self.local_member.node) {
            return None;
        }
        Some(LeaseHeartbeatAck {
            voter_node: self.local_member.node.clone(),
            voter_creation: self.local_member.creation,
            ring_view_epoch: self.ring_view_epoch(),
            echoed_sent_at_ms: req.sent_at_ms,
            durable_stores,
        })
    }

    /// Renew the local [`QuorumLease`] once per heartbeat round, from when the round started:
    /// a voter's answer vouches for no time after the question was sent.
    /// The latest round must still belong to the current local view, its lease must not have
    /// run out by `now_ms`, and its echoed send time and live voter incarnations must
    /// establish a distinct majority.
    pub fn record_lease_acks(&self, acks: &[LeaseHeartbeatAck], now_ms: u64) -> bool {
        let ring = self.ring.lock().unwrap_or_else(PoisonError::into_inner);
        // When renewals are paused (test lease-expiry hold), return early without
        // bumping partition_generation or reporting false renewal success.
        if self.quorum.is_renewals_paused() {
            return false;
        }
        let mut round = self
            .lease_round
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let Some(LeaseRound {
            sent_at,
            started,
            view: view @ Some(_),
        }) = round.as_mut()
        else {
            return false;
        };
        if *view != Some(ring.ring_view_epoch()) {
            return false;
        }
        let lease = self.lease_ttl().max(MIN_LEASE_TTL).as_millis();
        if now_ms
            .checked_sub(*started)
            .is_none_or(|elapsed| u128::from(elapsed) > lease)
        {
            return false;
        }
        let mut distinct: HashSet<&NodeName> = HashSet::new();
        distinct.insert(&self.local_member.node);
        for ack in acks {
            if ack.echoed_sent_at_ms == *sent_at
                && self.configured_voters.contains(&ack.voter_node)
                && ring.contains_incarnation(&ack.voter_node, ack.voter_creation)
            {
                distinct.insert(&ack.voter_node);
            }
        }
        if distinct.len() > self.configured_voters.len() / 2 {
            // Regaining a lapsed lease ends this node's partition, so the next one starts
            // fresh branches.
            if !self.quorum.is_lease_valid(self.lease_ttl(), now_ms) {
                self.partition_generation.fetch_add(1, Ordering::AcqRel);
            }
            self.quorum.renew(distinct.len() as u32, *started);
            *view = None;
            true
        } else {
            false
        }
    }

    /// Gate BOTH mutating AND volatile read turns for `key` at `now_ms`.
    ///
    /// # Errors
    ///
    /// Under `PartitionPolicy::Consistency`, uses the shared activation lease and
    /// evicts any cached residence when the lease rejects the turn.
    pub fn check_turn_admission(
        &self,
        key: &GrainKey,
        policy: PartitionPolicy,
        now_ms: u64,
    ) -> Result<TurnExecutionMode, GrainError> {
        let _ring = self.ring.lock().unwrap_or_else(PoisonError::into_inner);
        match policy {
            PartitionPolicy::Consistency { .. } => {
                self.check_consistency(key, policy, now_ms)?;
                Ok(TurnExecutionMode::Primary)
            }
            PartitionPolicy::Availability => {
                if self.quorum.is_lease_valid(self.lease_ttl(), now_ms) {
                    return Ok(TurnExecutionMode::Primary);
                }
                Ok(TurnExecutionMode::MinorityBranch)
            }
        }
    }

    fn check_consistency(
        &self,
        key: &GrainKey,
        policy: PartitionPolicy,
        now_ms: u64,
    ) -> Result<(), GrainError> {
        if let Err(error) = self.quorum.check_policy(policy, now_ms) {
            if self.directory.invalidate(key).is_some() {
                self.evicted_zombies.fetch_add(1, Ordering::AcqRel);
            }
            return Err(error);
        }
        Ok(())
    }

    /// Build a 1-RTT [`GrainProbeReq`] for `key`.
    #[must_use]
    pub fn build_residence_probe(&self, key: GrainKey) -> GrainProbeReq {
        let probe_id = self.next_id.fetch_add(1, Ordering::Relaxed);
        GrainProbeReq {
            probe_id,
            ring_view_epoch: self.ring_view_epoch(),
            key,
        }
    }

    /// Answer an inbound [`GrainProbeReq`] from this node's local [`GrainDirectory`] if the
    /// grain is hosted locally (`node_slot == local_member.node_slot` and matching `creation`).
    #[must_use]
    pub fn handle_residence_probe(&self, req: &GrainProbeReq) -> GrainProbeResp {
        let residence = self.directory.lookup(&req.key).and_then(|res| {
            if res.node_slot == self.local_member.node_slot
                && res.creation == self.local_member.creation
            {
                Some(ClusterGrainResidence::from_local_residence(
                    self.local_member.node.clone(),
                    res,
                ))
            } else {
                None
            }
        });
        GrainProbeResp {
            probe_id: req.probe_id,
            responder: self.local_member.node.clone(),
            responder_creation: self.local_member.creation,
            residence,
        }
    }

    /// Complete 1-RTT Arbiter failover resolution from peer [`GrainProbeResp`] replies:
    /// adopts any live residence on a current ring member without restarting the grain, or
    /// falls back to fenced `locate_or_activate` when unhosted and given a PID allocator.
    ///
    /// # Errors
    ///
    /// Returns [`GrainError`] if quorum/lease checks fail, activation backpressure saturates,
    /// fenced storage loading fails, or no live residence or allocator is available.
    pub fn complete_failover_probe<F>(
        &self,
        key: &GrainKey,
        options: GrainOptions,
        store: &dyn GrainStorageAdapter,
        now_ms: u64,
        probe_responses: &[GrainProbeResp],
        allocate_local_pid: Option<F>,
    ) -> Result<FailoverResolveOutcome, GrainError>
    where
        F: FnOnce(GrainEpoch) -> RawWord,
    {
        let ring = self.ring.lock().unwrap_or_else(PoisonError::into_inner);
        if matches!(options.partition, PartitionPolicy::Consistency { .. }) {
            self.check_consistency(key, options.partition, now_ms)?;
        }

        let resolve_residence = |ring: &ConsistentHashRing, residence: GrainResidence| {
            let member = ring
                .member_at(residence.node_slot, residence.creation)
                .ok_or(GrainError::GrainNotFound)?;
            Ok(FailoverResolveOutcome::AdoptedExisting(
                ClusterGrainResidence::from_local_residence(member.node.clone(), residence),
            ))
        };
        if let Some(best) = probe_responses
            .iter()
            .filter(|resp| ring.contains_incarnation(&resp.responder, resp.responder_creation))
            .filter_map(|resp| resp.residence.as_ref())
            .filter(|res| ring.contains_incarnation(&res.node, res.creation))
            .max_by_key(|res| res.epoch)
        {
            let best = self.localize(best.clone());
            let proposed = best.to_local_residence();
            let adopted_local = self.arbiter.adopt_from_probe(key.clone(), proposed);
            return if adopted_local == proposed {
                Ok(FailoverResolveOutcome::AdoptedExisting(best))
            } else {
                resolve_residence(&ring, adopted_local)
            };
        }

        // A probe-only caller can use a cached local residence but cannot publish a new one.
        let Some(allocate_local_pid) = allocate_local_pid else {
            return resolve_residence(
                &ring,
                self.directory
                    .lookup(key)
                    .ok_or(GrainError::GrainNotFound)?,
            );
        };
        drop(ring);
        let slot = self.local_member.node_slot;
        let creation = self.local_member.creation;
        let activated = self
            .arbiter
            .locate_or_activate(key, options, store, now_ms, |epoch| {
                (allocate_local_pid(epoch), slot, creation)
            })?;
        if activated.was_existing {
            let ring = self.ring.lock().unwrap_or_else(PoisonError::into_inner);
            resolve_residence(&ring, activated.residence)
        } else {
            Ok(FailoverResolveOutcome::ActivatedNew(activated))
        }
    }

    /// Apply an inbound [`GrainCacheHint`] (`{grain_passivated, ...}` or `{grain_moved, ...}`)
    /// to this node's [`GrainDirectory`].
    pub fn apply_cache_hint(&self, hint: &GrainCacheHint) -> bool {
        self.localize_hint(hint.clone())
            .apply_to_directory(&self.directory)
    }

    /// Convert a [`ForwarderReply`] from a local
    /// [`ForwardingBuffer`](dreamvm_core_actor::grain::ForwardingBuffer) stub into a wire
    /// [`GrainCacheHint`].
    #[must_use]
    pub fn hint_from_forwarder_reply(
        &self,
        reply: &ForwarderReply,
        dest_node_for_move: Option<(&NodeName, u32, u32)>,
    ) -> GrainCacheHint {
        match reply {
            ForwarderReply::GrainPassivated { key, epoch } => GrainCacheHint::GrainPassivated {
                key: key.clone(),
                epoch: *epoch,
            },
            ForwarderReply::GrainMoved {
                key,
                to_node_slot,
                new_pid,
                new_epoch,
            } => {
                let (new_node, new_creation, schema) = match dest_node_for_move {
                    Some((n, c, s)) => (n.clone(), c, s),
                    None => (
                        self.local_member.node.clone(),
                        self.local_member.creation,
                        1,
                    ),
                };
                GrainCacheHint::GrainMoved {
                    key: key.clone(),
                    new_node,
                    new_node_slot: *to_node_slot,
                    new_creation,
                    new_pid: *new_pid,
                    new_epoch: *new_epoch,
                    schema,
                }
            }
        }
    }

    /// Force the quorum lease to expire immediately under the coordinator's ring
    /// lock, atomically pausing renewals and clearing the renewal timestamp.
    ///
    /// Test-only: makes `PartitionPolicy::Consistency` turns return `LeaseExpired`
    /// until [`restore_lease_heartbeats`](Self::restore_lease_heartbeats) is called.
    #[cfg(feature = "test-observability")]
    pub fn force_expire_lease_now(&self) {
        let _ring = self.ring.lock().unwrap_or_else(PoisonError::into_inner);
        self.quorum.pause_and_expire_lease();
    }

    /// Resume heartbeat renewals after [`Self::force_expire_lease_now`].
    /// The lease stays expired until a heartbeat round renews it.
    #[cfg(feature = "test-observability")]
    pub fn restore_lease_heartbeats(&self) {
        let _ring = self.ring.lock().unwrap_or_else(PoisonError::into_inner);
        self.quorum.resume_renewals();
    }
}
