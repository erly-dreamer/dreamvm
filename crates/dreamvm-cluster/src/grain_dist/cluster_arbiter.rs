//! Cluster grain coordinator: 1-RTT failover residence probing, majority-quorum
//! `lease_ttl` read/write fencing, `Availability` minority branching and heal `merge`,
//! and zero-drop `ForwardingBuffer` -> `HandoffFlushed` live teleportation.

#![forbid(unsafe_code)]

use core::sync::atomic::{AtomicU64, Ordering};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use dreamvm_core_actor::grain::{
    ActivationSemaphore, ArbiterActivationResult, ArbiterShard, BranchId, BranchMeta, BranchRecord,
    DEFAULT_LEASE_TTL, DEFAULT_MAX_CONCURRENT_ACTIVATIONS, ForwarderReply, ForwardingBuffer,
    GrainDirectory, GrainEpoch, GrainError, GrainKey, GrainOptions, GrainResidence,
    GrainStorageAdapter, HandoffTargetBuffer, JournalRecord, PartitionPolicy, QuorumLease,
    SnapshotPayloadKind, SnapshotRecord,
};
use dreamvm_core_word::RawWord;
use erly_symbols::NodeName;

use super::protocol::{
    ClusterGrainResidence, GrainCacheHint, GrainProbeReq, GrainProbeResp, HandoffFrame,
    LeaseHeartbeatAck, LeaseHeartbeatReq, MAX_TELEPORT_CHUNK_BYTES, ReassembledTeleportState,
    TeleportReassembler, frame_live_handoff,
};
use super::ring::{ConsistentHashRing, RingMember};

/// Reassembled teleported grain state paired with causal FIFO envelopes released on `HandoffFlushed`.
pub type CompletedHandoffOutput = (ReassembledTeleportState, Vec<Vec<u8>>);

/// Execution placement verdict returned by [`ClusterGrainCoordinator::check_turn_admission`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TurnExecutionMode {
    /// Primary timeline execution (majority quorum holds, or single-node cluster).
    Primary,
    /// Minority-partition execution under `PartitionPolicy::Availability` writing to `branch_id`.
    MinorityBranch(BranchId),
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
    expected_handoff_id: u64,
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
        if *total_chunks == 0 {
            let done = reassembler.finish_state()?;
            Ok(Self {
                reassembler: None,
                completed_state: Some(done),
                barrier: HandoffTargetBuffer::new(),
                expected_handoff_id: *handoff_id,
                streamed_count: 0,
            })
        } else {
            Ok(Self {
                reassembler: Some(reassembler),
                completed_state: None,
                barrier: HandoffTargetBuffer::new(),
                expected_handoff_id: *handoff_id,
                streamed_count: 0,
            })
        }
    }

    /// Returns `true` once `HandoffFlushed` has opened the delivery barrier.
    #[must_use]
    pub const fn is_flushed(&self) -> bool {
        self.barrier.is_flushed()
    }

    /// Inspect the reassembled state once all `StateChunk` frames have arrived.
    #[must_use]
    pub const fn completed_state(&self) -> Option<&ReassembledTeleportState> {
        self.completed_state.as_ref()
    }

    /// Submit a direct external `Epoch N+1` envelope: held behind the barrier until
    /// `HandoffFlushed` arrives, or returned immediately afterwards.
    pub fn submit_direct_epoch_next(&mut self, envelope_bytes: Vec<u8>) -> Option<Vec<u8>> {
        self.barrier.receive_direct_epoch_next(envelope_bytes)
    }

    /// Apply the next [`HandoffFrame`]. When [`HandoffFrame::HandoffFlushed`] completes,
    /// returns `Some((reassembled_state, ordered_envelopes))` in strict causal FIFO order.
    ///
    /// # Errors
    ///
    /// Returns [`GrainError`] on mismatched `handoff_id`, out-of-bounds chunks, out-of-order
    /// `ForwardedEnvelope` sequence numbers, or premature `HandoffFlushed`.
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
                if reasm.push_chunk(handoff_id, chunk_idx, data)? {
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
                let state = self.completed_state.clone().ok_or_else(|| {
                    GrainError::HandoffFailed(
                        "HandoffFlushed arrived before state chunks completed".into(),
                    )
                })?;
                let ordered = self.barrier.mark_handoff_flushed();
                Ok(Some((state, ordered)))
            }
        }
    }
}

/// Per-node distributed grain coordinator managing the `(NodeName, creation)` ring,
/// majority-quorum `lease_ttl` fencing, `Availability` minority branches, 1-RTT failover
/// probes, cache hints, and live handoffs.
#[derive(Debug)]
pub struct ClusterGrainCoordinator {
    local_member: RingMember,
    configured_voters: HashSet<NodeName>,
    ring: Mutex<ConsistentHashRing>,
    // Latest send time and, while its round can renew the lease, its local view.
    // Read and write under the ring lock so a round cannot cross publication.
    lease_round: Mutex<Option<(u64, Option<u32>)>>,
    lease_ttl_ms: AtomicU64,
    directory: Arc<GrainDirectory>,
    quorum: Arc<QuorumLease>,
    semaphore: Arc<ActivationSemaphore>,
    arbiter: ArbiterShard,
    next_id: AtomicU64,
    active_branches: Mutex<HashMap<GrainKey, BranchRecord>>,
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
        let directory = Arc::new(GrainDirectory::new());
        let quorum = Arc::new(QuorumLease::new(1, 1, now_ms));
        let semaphore = Arc::new(ActivationSemaphore::new(DEFAULT_MAX_CONCURRENT_ACTIVATIONS));
        Self::with_shared_state(
            local_member,
            configured_voters,
            now_ms,
            directory,
            quorum,
            semaphore,
        )
    }

    /// Construct a coordinator sharing an existing host [`GrainDirectory`], [`QuorumLease`], and
    /// [`ActivationSemaphore`].
    #[must_use]
    pub fn with_shared_state(
        local_member: RingMember,
        configured_voters: impl IntoIterator<Item = NodeName>,
        now_ms: u64,
        directory: Arc<GrainDirectory>,
        quorum: Arc<QuorumLease>,
        semaphore: Arc<ActivationSemaphore>,
    ) -> Self {
        let mut voters: HashSet<NodeName> = configured_voters.into_iter().collect();
        voters.insert(local_member.node.clone());
        let voter_count = u32::try_from(voters.len()).unwrap_or(u32::MAX).max(1);
        let initial_ring = ConsistentHashRing::from_members([local_member.clone()]);
        let initial_view = initial_ring.ring_view_epoch();
        quorum.set_voters(voter_count, 1);
        if voter_count <= 1 {
            quorum.renew(1, now_ms);
        }
        let arbiter = ArbiterShard::new(
            initial_view,
            Arc::clone(&directory),
            Arc::clone(&quorum),
            Arc::clone(&semaphore),
        );
        Self {
            local_member,
            configured_voters: voters,
            ring: Mutex::new(initial_ring),
            lease_round: Mutex::new(None),
            lease_ttl_ms: AtomicU64::new(
                u64::try_from(DEFAULT_LEASE_TTL.as_millis()).unwrap_or(u64::MAX),
            ),
            directory,
            quorum,
            semaphore,
            arbiter,
            next_id: AtomicU64::new(1),
            active_branches: Mutex::new(HashMap::new()),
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
    pub fn current_ring(&self) -> ConsistentHashRing {
        self.ring
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Current `ring_view_epoch`.
    #[must_use]
    pub fn ring_view_epoch(&self) -> u32 {
        self.ring
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .ring_view_epoch()
    }

    /// Number of local zombie grains evicted due to lease expiry or stale epochs.
    #[must_use]
    pub fn evicted_zombie_count(&self) -> u64 {
        self.evicted_zombies.load(Ordering::Acquire)
    }

    /// Apply a new live cluster membership view at `now_ms`.
    ///
    /// Automatically advances `ring_view_epoch` (including when a peer restarts under the same
    /// `NodeName` with a new `creation`), evicts departed/restarted incarnations from the local
    /// `GrainDirectory`, updates voter counts, and renews the quorum lease when majority holds.
    /// If a changed incarnation set cannot advance the epoch, the previous view stays published
    /// and loses its quorum.
    pub fn update_membership(
        &self,
        live_members: impl IntoIterator<Item = RingMember>,
        now_ms: u64,
    ) -> u32 {
        let mut members: Vec<RingMember> = live_members.into_iter().collect();
        if !members
            .iter()
            .any(|m| m.node == self.local_member.node && m.creation == self.local_member.creation)
        {
            members.push(self.local_member.clone());
        }

        let mut ring = self.ring.lock().unwrap_or_else(PoisonError::into_inner);
        let mut round = self
            .lease_round
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some((_, view)) = round.as_mut() {
            *view = None;
        }
        let configured_count = u32::try_from(self.configured_voters.len()).unwrap_or(u32::MAX);
        let Some((next_ring, departed)) = ring.try_advance(members) else {
            self.quorum.set_voters(configured_count, 0);
            return ring.ring_view_epoch();
        };
        let live_voters = next_ring
            .members()
            .iter()
            .filter(|m| self.configured_voters.contains(&m.node))
            .count() as u32;
        next_ring.invalidate_departed_in_directory(&departed, &self.directory);
        if live_voters > configured_count / 2 {
            self.quorum.renew(live_voters, now_ms);
        } else {
            self.quorum.set_voters(configured_count, live_voters);
        }
        let epoch = next_ring.ring_view_epoch();
        self.arbiter.set_ring_view_epoch(epoch);
        *ring = next_ring;
        epoch
    }

    /// Build a [`LeaseHeartbeatReq`] to send to connected cluster voters at `now_ms`.
    /// Use increasing send times to start new renewal rounds.
    #[must_use]
    pub fn build_lease_heartbeat(&self, now_ms: u64) -> LeaseHeartbeatReq {
        let ring = self.ring.lock().unwrap_or_else(PoisonError::into_inner);
        let epoch = ring.ring_view_epoch();
        let mut round = self
            .lease_round
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if (epoch != u32::MAX || self.quorum.has_quorum())
            && round.is_none_or(|(sent_at, _)| now_ms > sent_at)
        {
            *round = Some((now_ms, Some(epoch)));
        }
        LeaseHeartbeatReq {
            from_node: self.local_member.node.clone(),
            from_creation: self.local_member.creation,
            ring_view_epoch: epoch,
            sent_at_ms: now_ms,
        }
    }

    /// Respond to an inbound [`LeaseHeartbeatReq`] if `local_member` is a configured voter.
    #[must_use]
    pub fn handle_lease_heartbeat(&self, req: &LeaseHeartbeatReq) -> Option<LeaseHeartbeatAck> {
        if !self.configured_voters.contains(&self.local_member.node) {
            return None;
        }
        Some(LeaseHeartbeatAck {
            voter_node: self.local_member.node.clone(),
            voter_creation: self.local_member.creation,
            ring_view_epoch: self.ring_view_epoch(),
            echoed_sent_at_ms: req.sent_at_ms,
        })
    }

    /// Renew the local [`QuorumLease`] once per heartbeat round at `now_ms`.
    /// The latest round must still belong to the current local view, and its echoed
    /// send time and live voter incarnations must establish a distinct majority.
    pub fn record_lease_acks(&self, acks: &[LeaseHeartbeatAck], now_ms: u64) -> bool {
        let ring = self.ring.lock().unwrap_or_else(PoisonError::into_inner);
        let mut round = self
            .lease_round
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let Some((sent_at, Some(epoch))) = *round else {
            return false;
        };
        if epoch != ring.ring_view_epoch() || now_ms < sent_at {
            return false;
        }
        let mut distinct: HashSet<&NodeName> = HashSet::new();
        distinct.insert(&self.local_member.node);
        for ack in acks {
            if ack.echoed_sent_at_ms == sent_at
                && self.configured_voters.contains(&ack.voter_node)
                && ring.contains_incarnation(&ack.voter_node, ack.voter_creation)
            {
                distinct.insert(&ack.voter_node);
            }
        }
        if distinct.len() > self.configured_voters.len() / 2 {
            self.quorum.renew(distinct.len() as u32, now_ms);
            *round = Some((sent_at, None));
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
        schema: u32,
        now_ms: u64,
    ) -> Result<TurnExecutionMode, GrainError> {
        let _ring = self.ring.lock().unwrap_or_else(PoisonError::into_inner);
        if self.configured_voters.len() <= 1 {
            return Ok(TurnExecutionMode::Primary);
        }

        match policy {
            PartitionPolicy::Consistency { .. } => {
                self.check_consistency(key, policy, now_ms)?;
                Ok(TurnExecutionMode::Primary)
            }
            PartitionPolicy::Availability => {
                if self.quorum.is_lease_valid(self.lease_ttl(), now_ms) {
                    return Ok(TurnExecutionMode::Primary);
                }
                let mut branches = self
                    .active_branches
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner);
                let entry = branches.entry(key.clone()).or_insert_with(|| {
                    let seq = self.next_id.fetch_add(1, Ordering::Relaxed);
                    let high = u128::from(key.stable_hash()) << 64;
                    let low = (u128::from(self.local_member.creation) << 32) | u128::from(seq);
                    let branch_id = BranchId(high | low | 1);
                    BranchRecord {
                        branch_id,
                        schema,
                        snapshot: None,
                        journal_entries: Vec::new(),
                        meta: BranchMeta {
                            branch_id,
                            created_epoch_ms: now_ms,
                            node_name: self.local_member.node.as_str().to_owned(),
                            creation: self.local_member.creation,
                        },
                    }
                });
                Ok(TurnExecutionMode::MinorityBranch(entry.branch_id))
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

    /// Clear any cached minority-partition branch state for `key` after partition-heal reconciliation.
    pub fn clear_active_branch(&self, key: &GrainKey) {
        self.active_branches
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(key);
    }

    /// Persist divergent minority-partition state and/or journal entries into `store.put_branch`
    /// without touching the majority timeline's epoch fence.
    ///
    /// # Errors
    ///
    /// Returns [`GrainError`] if this node is not in a minority branch mode or if `put_branch`
    /// fails in storage.
    pub fn record_availability_branch_turn(
        &self,
        store: &dyn GrainStorageAdapter,
        key: &GrainKey,
        schema: u32,
        snapshot_bytes: Option<Vec<u8>>,
        journal_entry: Option<JournalRecord>,
        now_ms: u64,
    ) -> Result<BranchId, GrainError> {
        let mode = self.check_turn_admission(key, PartitionPolicy::Availability, schema, now_ms)?;
        let branch_id = match mode {
            TurnExecutionMode::MinorityBranch(id) => id,
            TurnExecutionMode::Primary => {
                return Err(GrainError::InvalidKey(
                    "record_availability_branch_turn called while node holds majority quorum"
                        .into(),
                ));
            }
        };
        let record = {
            let mut branches = self
                .active_branches
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            let entry = branches.get_mut(key).ok_or(GrainError::GrainNotFound)?;
            entry.schema = schema;
            if let Some(bytes) = snapshot_bytes {
                entry.snapshot = Some(SnapshotRecord {
                    epoch: 0,
                    last_turn_seq: entry.journal_entries.len() as u64,
                    schema,
                    payload_kind: SnapshotPayloadKind::PortableEtf,
                    bytes,
                    dedup_entries: Vec::new(),
                });
            }
            if let Some(j) = journal_entry {
                entry.journal_entries.push(j);
            }
            entry.clone()
        };
        store.put_branch(key, &record)?;
        Ok(branch_id)
    }

    /// Reconcile all divergent `Availability` branches for `key` after partition heal:
    /// `store.list_branches(key)` -> `merge(&mut primary_state, &branch)` -> fenced
    /// `store.put_snapshot` -> `store.delete_branch`.
    ///
    /// # Errors
    ///
    /// Returns [`GrainError::MinorityPartition`] if majority quorum is not yet restored, or
    /// propagates storage and user `merge` errors.
    #[allow(clippy::too_many_arguments)]
    pub fn reconcile_availability_branches<S, FInit, FEncode, FMerge>(
        &self,
        store: &dyn GrainStorageAdapter,
        key: &GrainKey,
        schema: u32,
        now_ms: u64,
        init_or_decode_primary: FInit,
        mut merge_branch: FMerge,
        encode_primary: FEncode,
    ) -> Result<(usize, GrainEpoch, S), GrainError>
    where
        FInit: FnOnce(Option<&SnapshotRecord>, &[JournalRecord]) -> Result<S, GrainError>,
        FMerge: FnMut(&mut S, &BranchRecord) -> Result<(), GrainError>,
        FEncode: FnOnce(&S) -> Result<Vec<u8>, GrainError>,
    {
        if !self.quorum.has_quorum() {
            return Err(GrainError::MinorityPartition);
        }
        let mut branches = store.list_branches(key)?;
        branches.sort_by_key(|b| b.branch_id);

        let min_epoch = GrainEpoch::volatile(
            self.ring_view_epoch(),
            self.next_id.fetch_add(1, Ordering::Relaxed) as u32,
        );
        let loaded = store.fence_bump_and_load(key, min_epoch.as_u64())?;
        let new_epoch = GrainEpoch(loaded.epoch);
        let last_seq = loaded
            .journal
            .last()
            .map(JournalRecord::turn_seq)
            .or_else(|| loaded.snapshot.as_ref().map(|s| s.last_turn_seq))
            .unwrap_or(0);

        let mut primary = init_or_decode_primary(loaded.snapshot.as_ref(), &loaded.journal)?;
        if branches.is_empty() {
            return Ok((0, new_epoch, primary));
        }

        let merged_count = branches.len();
        for branch in &branches {
            merge_branch(&mut primary, branch)?;
        }

        let merged_bytes = encode_primary(&primary)?;
        let merged_snap = SnapshotRecord {
            epoch: new_epoch.as_u64(),
            last_turn_seq: last_seq,
            schema,
            payload_kind: SnapshotPayloadKind::PortableEtf,
            bytes: merged_bytes,
            dedup_entries: loaded
                .snapshot
                .as_ref()
                .map_or_else(Vec::new, |s| s.dedup_entries.clone()),
        };
        store.put_snapshot(key, new_epoch.as_u64(), &merged_snap, last_seq)?;

        for branch in &branches {
            store.delete_branch(key, branch.branch_id)?;
        }
        self.active_branches
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(key);
        let _ = now_ms;

        Ok((merged_count, new_epoch, primary))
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
                .members()
                .iter()
                .find(|member| {
                    member.node_slot == residence.node_slot && member.creation == residence.creation
                })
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
            let proposed = best.to_local_residence();
            let adopted_local = self.arbiter.adopt_from_probe(key.clone(), proposed);
            return if adopted_local == proposed {
                Ok(FailoverResolveOutcome::AdoptedExisting(best.clone()))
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
        hint.apply_to_directory(&self.directory)
    }

    /// Convert a [`ForwarderReply`] from a local [`ForwardingBuffer`] stub into a wire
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

    /// Execute source-side live handoff freeze, build `<= 64 KiB` chunked [`HandoffFrame`]s
    /// (including all pre-handoff `ForwardingBuffer` FIFO envelopes up to `HandoffFlushed`),
    /// update the local directory to the new residence, and return `(frames, move_hint)`.
    ///
    /// # Errors
    ///
    /// Returns [`GrainError::HandoffFailed`] if the state payload exceeds `u32::MAX` bytes.
    #[allow(clippy::too_many_arguments)]
    pub fn execute_source_live_handoff(
        &self,
        forwarder: &mut ForwardingBuffer<Vec<u8>>,
        key: GrainKey,
        from_epoch: GrainEpoch,
        target_member: &RingMember,
        new_pid: RawWord,
        new_epoch: GrainEpoch,
        schema: u32,
        payload_kind: SnapshotPayloadKind,
        state_bytes: &[u8],
        code_blake3_hash: Option<[u8; 32]>,
    ) -> Result<(Vec<HandoffFrame>, GrainCacheHint), GrainError> {
        let handoff_id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let pre_handoff = forwarder.finish_live_handoff_snapshot(
            key.clone(),
            target_member.node_slot,
            new_pid,
            new_epoch,
        );
        let frames = frame_live_handoff(
            handoff_id,
            key.clone(),
            from_epoch,
            new_epoch,
            schema,
            payload_kind,
            state_bytes,
            code_blake3_hash,
            &pre_handoff,
            MAX_TELEPORT_CHUNK_BYTES,
        )?;
        let move_hint = GrainCacheHint::GrainMoved {
            key,
            new_node: target_member.node.clone(),
            new_node_slot: target_member.node_slot,
            new_creation: target_member.creation,
            new_pid,
            new_epoch,
            schema,
        };
        move_hint.apply_to_directory(&self.directory);
        Ok((frames, move_hint))
    }
}
