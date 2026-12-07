//! Integration tests for `dreamvm_cluster::grain_dist`:
//! 1. 128-vnode `(NodeName, creation)` ring & same-name restart cache invalidation,
//! 2. 1-RTT Arbiter failover residence probe adoption vs fenced fresh activation,
//! 3. `PartitionPolicy::Consistency` majority quorum + `lease_ttl` read/write fencing,
//! 4. `PartitionPolicy::Availability` minority branch writes leave the majority snapshot alone,
//! 5. `{grain_passivated, ...}` vs `{grain_moved, ...}` hints & live handoff in chunks of
//!    at most `MAX_TELEPORT_CHUNK_BYTES`, keeping `ForwardingBuffer` -> `HandoffFlushed`
//!    causal FIFO ordering.

#![cfg(feature = "grains")]
#![forbid(unsafe_code)]

use std::time::Duration;

use dreamvm_cluster::grain_dist::{
    ClusterGrainCoordinator, ConsistentHashRing, FailoverResolveOutcome, GrainCacheHint,
    GrainWireMessage, HandoffFrame, HandoffId, MAX_TELEPORT_CHUNK_BYTES, RingMember,
    TargetHandoffSession, TurnExecutionMode, VNODES_PER_MEMBER, deterministic_view_epoch,
};
use dreamvm_core_actor::grain::{
    BranchMeta, BranchRecord, DurabilityMode, ForwardingBuffer, GrainEpoch, GrainError, GrainKey,
    GrainOptions, GrainResidence, GrainStorageAdapter, InMemoryGrainStore, JournalRecord,
    JournalTurnKind, PartitionPolicy, SnapshotPayloadKind, SnapshotRecord,
};
use dreamvm_core_word::RawWord;
use erly_symbols::NodeName;

fn member(name: &str, creation: u32, slot: u32) -> RingMember {
    RingMember::new(
        NodeName::parse(name).expect("valid node name"),
        creation,
        slot,
    )
}

/// Run one heartbeat round from `coord`, started at `now_ms` and answered by `voter`.
fn renew_lease(coord: &ClusterGrainCoordinator, voter: &RingMember, now_ms: u64) -> bool {
    let beat = coord.build_lease_heartbeat(now_ms, Vec::new());
    let ack = ClusterGrainCoordinator::new(voter.clone(), [], now_ms)
        .handle_lease_heartbeat(&beat, Vec::new())
        .expect("voter ack");
    coord.record_lease_acks(&[ack], now_ms)
}

#[test]
fn ring_refreshes_slots_without_changing_incarnation_epoch() {
    let initial = member("n1@127.0.0.1", 1, 1);
    let ring = ConsistentHashRing::from_members([initial.clone()]);
    let relocated = RingMember {
        node_slot: 2,
        ..initial.clone()
    };
    let (next, departed) = ring.advance_from([relocated.clone()]);
    assert_eq!(next.ring_view_epoch(), ring.ring_view_epoch());
    assert_eq!(next.members(), &[relocated]);
    assert_eq!(departed, [initial]);
}

#[test]
fn heartbeat_quorum_uses_only_acks_from_the_initiating_round_and_view() {
    let first = member("a@localhost", 1, 1);
    let second = member("b@localhost", 1, 2);
    let third = member("c@localhost", 1, 3);
    let voters = [first.node.clone(), second.node.clone(), third.node.clone()];
    let coordinator = ClusterGrainCoordinator::new(first.clone(), voters.clone(), 1);
    let peer = ClusterGrainCoordinator::new(second.clone(), voters, 1);
    coordinator.update_membership([first.clone(), second.clone()]);
    let older = coordinator.build_lease_heartbeat(2, Vec::new());
    let old_ack = peer.handle_lease_heartbeat(&older, Vec::new()).unwrap();
    let current = coordinator.build_lease_heartbeat(3, Vec::new());
    let ack = peer.handle_lease_heartbeat(&current, Vec::new()).unwrap();
    assert!(!coordinator.record_lease_acks(&[old_ack], 4));
    assert!(coordinator.record_lease_acks(std::slice::from_ref(&ack), 4));
    assert!(!coordinator.record_lease_acks(&[ack], 5));
    let outstanding = coordinator.build_lease_heartbeat(5, Vec::new());
    let late_ack = peer
        .handle_lease_heartbeat(&outstanding, Vec::new())
        .unwrap();
    coordinator.update_membership([first, second, third]);
    assert!(!coordinator.record_lease_acks(&[late_ack], 7));
}

#[test]
fn ring_128_vnodes_and_same_name_restart_advances_epoch_and_invalidates_stale_creation() {
    let n1 = member("n1@127.0.0.1", 1, 1);
    let n2_v1 = member("n2@127.0.0.1", 1, 2);
    let n3 = member("n3@127.0.0.1", 1, 3);

    // Deterministic view fingerprint is order-independent.
    let ring_abc = ConsistentHashRing::from_members([n1.clone(), n2_v1.clone(), n3.clone()]);
    let ring_cba = ConsistentHashRing::from_members([n3.clone(), n1.clone(), n2_v1.clone()]);
    assert_eq!(ring_abc.vnode_count(), 3 * usize::from(VNODES_PER_MEMBER));
    assert_eq!(ring_abc.view_digest(), ring_cba.view_digest());
    assert_eq!(
        deterministic_view_epoch(&[n1.clone(), n2_v1.clone(), n3.clone()]),
        deterministic_view_epoch(&[n3.clone(), n2_v1.clone(), n1.clone()])
    );

    // Verify balanced key spread across all 3 members.
    let mut counts = [0usize; 3];
    for idx in 0..300 {
        let key = GrainKey::from_static("acct", format!("k-{idx}"));
        let owner = ring_abc.owner_for(&key).expect("non-empty ring");
        counts[(owner.node_slot - 1) as usize] += 1;
    }
    for c in counts {
        assert!(
            c >= 40,
            "expected balanced 128-vnode distribution, got {counts:?}"
        );
    }

    // Populate node 1's coordinator with residences on both n1 (creation=1) and n2 (creation=1).
    let coord = ClusterGrainCoordinator::new(
        n1.clone(),
        [n1.node.clone(), n2_v1.node.clone(), n3.node.clone()],
        1_000,
    );
    let epoch_v1 = coord.update_membership([n1.clone(), n2_v1.clone(), n3.clone()]);

    let key_on_n1 = GrainKey::from_static("acct", "stay-on-n1");
    let key_on_n2 = GrainKey::from_static("acct", "hosted-on-n2");
    coord.directory().insert_or_adopt(
        key_on_n1.clone(),
        GrainResidence {
            pid: RawWord::pid(101, 0),
            node_slot: 1,
            creation: 1,
            epoch: GrainEpoch(5),
            schema: 1,
        },
    );
    coord.directory().insert_or_adopt(
        key_on_n2.clone(),
        GrainResidence {
            pid: RawWord::pid(202, 0),
            node_slot: 2,
            creation: 1,
            epoch: GrainEpoch(6),
            schema: 1,
        },
    );

    // Now n2 crashes and immediately restarts under the SAME NodeName ("n2@127.0.0.1")
    // with creation = 2!
    let n2_v2 = member("n2@127.0.0.1", 2, 2);
    let epoch_v2 = coord.update_membership([n1.clone(), n2_v2.clone(), n3.clone()]);

    assert!(
        epoch_v2 > epoch_v1,
        "same-name restart with new creation must strictly advance ring_view_epoch ({epoch_v1} -> {epoch_v2})"
    );
    assert!(
        coord.directory().lookup(&key_on_n2).is_none(),
        "stale residence on (n2@127.0.0.1, creation=1) must be evicted"
    );
    assert!(
        coord.directory().lookup(&key_on_n1).is_some(),
        "healthy residence on surviving (n1@127.0.0.1, creation=1) must stay put"
    );
}

#[test]
fn arbiter_failover_1rtt_probe_adopts_live_residence_or_activates_fenced() {
    let n1 = member("n1@127.0.0.1", 1, 1);
    let n2 = member("n2@127.0.0.1", 1, 2);
    let n3 = member("n3@127.0.0.1", 1, 3);
    let store = InMemoryGrainStore::new();

    let c1 = ClusterGrainCoordinator::new(
        n1.clone(),
        [n1.node.clone(), n2.node.clone(), n3.node.clone()],
        1_000,
    );
    let c3 = ClusterGrainCoordinator::new(
        n3.clone(),
        [n1.node.clone(), n2.node.clone(), n3.node.clone()],
        1_000,
    );
    c1.update_membership([n1.clone(), n2.clone(), n3.clone()]);
    c3.update_membership([n1.clone(), n2.clone(), n3.clone()]);

    // Suppose `live_key` was arbitrated by n2, but is actively resident on surviving n3 at epoch 9!
    let live_key = GrainKey::from_static("session", "live-on-n3");
    let n3_res = GrainResidence {
        pid: RawWord::pid(3003, 0),
        node_slot: 3,
        creation: 1,
        epoch: GrainEpoch(9),
        schema: 2,
    };
    c3.directory().insert_or_adopt(live_key.clone(), n3_res);

    // n2 dies; n1 and n3 form the surviving 2-of-3 majority view.
    c1.update_membership([n1.clone(), n3.clone()]);
    c3.update_membership([n1.clone(), n3.clone()]);
    assert!(renew_lease(&c1, &n3, 2_000));

    // 1-RTT probe over ETF wire frames between new arbiter n1 and surviving peer n3:
    let probe_req = c1.build_residence_probe(live_key.clone());
    let wire_req = GrainWireMessage::ProbeReq(probe_req).encode_etf().unwrap();
    let GrainWireMessage::ProbeReq(decoded_req) = GrainWireMessage::decode_etf(&wire_req).unwrap()
    else {
        panic!("expected ProbeReq");
    };
    let resp_n3 = c3.handle_residence_probe(&decoded_req);
    let wire_resp = GrainWireMessage::ProbeResp(resp_n3).encode_etf().unwrap();
    let GrainWireMessage::ProbeResp(decoded_resp) =
        GrainWireMessage::decode_etf(&wire_resp).unwrap()
    else {
        panic!("expected ProbeResp");
    };

    let opts = GrainOptions::single()
        .durability(DurabilityMode::Snapshot)
        .schema(2);
    let mut spawned = false;
    let outcome = c1
        .complete_failover_probe(
            &live_key,
            opts,
            &store,
            2_010,
            &[decoded_resp],
            Some(|_ep| {
                spawned = true;
                RawWord::pid(1001, 0)
            }),
        )
        .unwrap();

    assert!(
        !spawned,
        "1-RTT probe must adopt live grain on n3 without spawning a duplicate activation"
    );
    match outcome {
        FailoverResolveOutcome::AdoptedExisting(adopted) => {
            assert_eq!(adopted.node, n3.node);
            assert_eq!(adopted.pid, RawWord::pid(3003, 0));
            assert_eq!(adopted.epoch, GrainEpoch(9));
        }
        other => panic!("expected AdoptedExisting, got {other:?}"),
    }
    assert_eq!(c1.directory().lookup(&live_key), Some(n3_res));

    // Conversely, an unhosted grain (`cold_key`) gets `None` from peers and activates freshly
    // via `fence_bump_and_load`!
    let cold_key = GrainKey::from_static("session", "unhosted-key");
    let cold_probe = c1.build_residence_probe(cold_key.clone());
    let cold_resp = c3.handle_residence_probe(&cold_probe);
    let probe_only = c1.complete_failover_probe::<fn(GrainEpoch) -> RawWord>(
        &cold_key,
        opts,
        &store,
        2_019,
        std::slice::from_ref(&cold_resp),
        None,
    );
    assert!(matches!(probe_only, Err(GrainError::GrainNotFound)));
    assert_eq!(store.current_epoch(&cold_key), 0);
    let cold_outcome = c1
        .complete_failover_probe(
            &cold_key,
            opts,
            &store,
            2_020,
            &[cold_resp],
            Some(|_ep| RawWord::pid(1999, 0)),
        )
        .unwrap();

    match cold_outcome {
        FailoverResolveOutcome::ActivatedNew(act) => {
            assert!(!act.was_existing);
            assert_eq!(act.residence.node_slot, 1);
            assert_eq!(act.residence.pid, RawWord::pid(1999, 0));
            assert!(act.residence.epoch >= GrainEpoch(1));
        }
        other => panic!("expected ActivatedNew, got {other:?}"),
    }

    let cached = c1
        .complete_failover_probe(
            &cold_key,
            opts,
            &store,
            2_021,
            &[],
            Some(|_| panic!("cached residence must not allocate another PID")),
        )
        .expect("cached lookup");
    let FailoverResolveOutcome::AdoptedExisting(adopted) = cached else {
        panic!("cached residence was reported as a new activation: {cached:?}");
    };
    assert_eq!(adopted.node, n1.node);
    assert_eq!(
        adopted.to_local_residence(),
        c1.directory().lookup(&cold_key).unwrap()
    );
}

#[test]
fn consistency_minority_lease_ttl_fences_both_volatile_reads_and_writes() {
    let n1 = member("n1@127.0.0.1", 1, 1);
    let n2 = member("n2@127.0.0.1", 1, 2);
    let n3 = member("n3@127.0.0.1", 1, 3);

    let c1 = ClusterGrainCoordinator::new(
        n1.clone(),
        [n1.node.clone(), n2.node.clone(), n3.node.clone()],
        10_000,
    );
    c1.update_membership([n1.clone(), n2.clone(), n3.clone()]);
    assert!(renew_lease(&c1, &n2, 10_000));

    let lease_ttl = Duration::from_millis(5_000);
    let policy = PartitionPolicy::Consistency { lease_ttl };
    let key = GrainKey::from_static("ledger", "acct-1");
    c1.directory().insert_or_adopt(
        key.clone(),
        GrainResidence {
            pid: RawWord::pid(77, 0),
            node_slot: 1,
            creation: 1,
            epoch: GrainEpoch(3),
            schema: 1,
        },
    );

    // Healthy majority before lease expiry (`14_999 < 15_000`): read/write turns admitted.
    assert_eq!(
        c1.check_turn_admission(&key, policy, 14_999),
        Ok(TurnExecutionMode::Primary)
    );

    // Silent blackhole partition where n1 has NOT yet observed `nodedown`, so `live_voters`
    // still looks like 3, EXCEPT no heartbeat acks renewed the lease!
    // Both activation and turn admission use the shared lease's inclusive TTL.
    assert_eq!(c1.quorum().check_policy(policy, 15_000), Ok(()));
    assert_eq!(
        c1.check_turn_admission(&key, policy, 15_000),
        Ok(TurnExecutionMode::Primary)
    );
    assert_eq!(
        c1.quorum().check_policy(policy, 15_001),
        Err(GrainError::LeaseExpired)
    );
    assert_eq!(
        c1.check_turn_admission(&key, policy, 15_001),
        Err(GrainError::LeaseExpired)
    );
    assert!(
        c1.directory().lookup(&key).is_none(),
        "expired lease must immediately evict local zombie residence"
    );
    assert_eq!(c1.evicted_zombie_count(), 1);

    // Heartbeat renewal from n2 restores majority quorum (`2 of 3`) at `now_ms = 16_000`.
    let hb = c1.build_lease_heartbeat(16_000, Vec::new());
    let c2 = ClusterGrainCoordinator::new(
        n2.clone(),
        [n1.node.clone(), n2.node.clone(), n3.node.clone()],
        16_000,
    );
    c2.update_membership([n1.clone(), n2.clone()]);
    let ack = c2
        .handle_lease_heartbeat(&hb, Vec::new())
        .expect("voter ack");
    assert!(c1.record_lease_acks(&[ack], 16_000));
    assert_eq!(
        c1.check_turn_admission(&key, policy, 18_000),
        Ok(TurnExecutionMode::Primary)
    );

    // Explicit `nodedown` leaving n1 isolated (`1 of 3` voters): immediately fails with `MinorityPartition`!
    c1.update_membership([n1.clone()]);
    assert_eq!(
        c1.check_turn_admission(&key, policy, 18_500),
        Err(GrainError::MinorityPartition)
    );
}

#[test]
fn availability_minority_branch_writes_leave_the_majority_snapshot_alone() {
    let n1 = member("n1@127.0.0.1", 1, 1);
    let n2 = member("n2@127.0.0.1", 1, 2);
    let n3 = member("n3@127.0.0.1", 1, 3);
    let store = InMemoryGrainStore::new();
    let key = GrainKey::from_static("cart", "user-42");

    // Seed majority state (`["book", "pen"]`) on `(n1, n2)`.
    let c1 = ClusterGrainCoordinator::new(
        n1.clone(),
        [n1.node.clone(), n2.node.clone(), n3.node.clone()],
        1_000,
    );
    c1.update_membership([n1.clone(), n2.clone()]);

    let loaded_maj = store.fence_bump_and_load(&key, 1).unwrap();
    let maj_snap = SnapshotRecord {
        epoch: loaded_maj.epoch,
        last_turn_seq: 1,
        schema: 1,
        payload_kind: SnapshotPayloadKind::PortableEtf,
        bytes: b"book,pen".to_vec(),
        dedup_entries: Vec::new(),
    };
    store
        .put_snapshot(&key, loaded_maj.epoch, &maj_snap, 1)
        .unwrap();

    // Meanwhile isolated minority node n3 (`1 of 3` voters) serves `Availability` turns
    // under a `BranchId` and stores them as a branch, leaving `maj_snap` alone.
    let c3 = ClusterGrainCoordinator::new(
        n3.clone(),
        [n1.node.clone(), n2.node.clone(), n3.node.clone()],
        1_100,
    );
    c3.update_membership([n3.clone()]);

    assert_eq!(
        c3.check_turn_admission(&key, PartitionPolicy::Availability, 1_200),
        Ok(TurnExecutionMode::MinorityBranch),
        "an isolated Availability node runs its turns on a minority branch"
    );
    assert_eq!(
        c3.check_turn_admission(&key, PartitionPolicy::Availability, 1_250),
        Ok(TurnExecutionMode::MinorityBranch),
        "the key stays on a minority branch for the whole partition"
    );
    let branch_id = dreamvm_core_actor::grain::BranchId::mint(n3.node.as_str(), n3.creation, 1);
    store
        .put_branch(
            &key,
            &BranchRecord {
                branch_id,
                origin_epoch: 1,
                schema: 1,
                snapshot: Some(SnapshotRecord {
                    epoch: 0,
                    last_turn_seq: 1,
                    schema: 1,
                    payload_kind: SnapshotPayloadKind::PortableEtf,
                    bytes: b"lamp".to_vec(),
                    dedup_entries: Vec::new(),
                }),
                journal_entries: vec![JournalRecord::TurnStart {
                    turn_seq: 1,
                    schema: 1,
                    request_id: None,
                    kind: JournalTurnKind::Call,
                    payload: b"mug".to_vec(),
                }],
                meta: BranchMeta {
                    branch_id,
                    created_epoch_ms: 1_200,
                    node_name: n3.node.as_str().to_owned(),
                    creation: n3.creation,
                },
            },
        )
        .unwrap();

    // Majority timeline snapshot is untouched prior to heal.
    assert_eq!(store.list_branches(&key).unwrap().len(), 1);
    assert_eq!(store.list_branches(&key).unwrap()[0].branch_id, branch_id);

    let majority = store.fence_bump_and_load(&key, 1).unwrap();
    assert_eq!(
        majority.snapshot.map(|s| s.bytes),
        Some(b"book,pen".to_vec())
    );
}

/// The frames a source sends to move `key` from epoch 4 to 5: the header, `state` in chunks
/// of at most `MAX_TELEPORT_CHUNK_BYTES`, the envelopes it held while frozen, and the flush.
fn handoff_frames(
    key: &GrainKey,
    state: &[u8],
    code_blake3_hash: Option<[u8; 32]>,
    forwarded: &[Vec<u8>],
) -> Vec<HandoffFrame> {
    let handoff_id = || HandoffId {
        source: NodeName::parse("n1@127.0.0.1").unwrap(),
        creation: 1,
        seq: 77,
    };
    let chunks: Vec<&[u8]> = state.chunks(MAX_TELEPORT_CHUNK_BYTES).collect();
    let mut frames = vec![HandoffFrame::BeginHandoff {
        handoff_id: handoff_id(),
        key: key.clone(),
        from_epoch: GrainEpoch(4),
        new_epoch: GrainEpoch(5),
        schema: 2,
        payload_kind: SnapshotPayloadKind::FastLaneAndEtf,
        total_state_bytes: state.len() as u32,
        total_chunks: chunks.len() as u32,
        code_blake3_hash,
    }];
    for (idx, data) in chunks.into_iter().enumerate() {
        frames.push(HandoffFrame::StateChunk {
            handoff_id: handoff_id(),
            chunk_idx: idx as u32,
            data: data.to_vec(),
        });
    }
    for (seq, envelope_bytes) in forwarded.iter().enumerate() {
        frames.push(HandoffFrame::ForwardedEnvelope {
            handoff_id: handoff_id(),
            seq: seq as u64,
            envelope_bytes: envelope_bytes.clone(),
        });
    }
    frames.push(HandoffFrame::HandoffFlushed {
        handoff_id: handoff_id(),
        key: key.clone(),
        new_epoch: GrainEpoch(5),
        forwarded_count: forwarded.len() as u64,
    });
    frames
}

#[test]
fn cache_hints_and_chunked_live_handoff_preserve_causal_fifo_across_64kib_frames() {
    let n1 = member("n1@127.0.0.1", 1, 1);
    let n2 = member("n2@127.0.0.1", 1, 2);
    let peer_cache =
        ClusterGrainCoordinator::new(n1.clone(), [n1.node.clone(), n2.node.clone()], 500);

    let key = GrainKey::from_static("room", "lobby-7");
    peer_cache.directory().insert_or_adopt(
        key.clone(),
        GrainResidence {
            pid: RawWord::pid(501, 0),
            node_slot: 1,
            creation: 1,
            epoch: GrainEpoch(4),
            schema: 1,
        },
    );

    // 1. `{grain_passivated, Key, Epoch}` clears peer directory entry -> next call asks Arbiter.
    let passivated_wire = GrainWireMessage::CacheHint(GrainCacheHint::GrainPassivated {
        key: key.clone(),
        epoch: GrainEpoch(4),
    })
    .encode_etf()
    .unwrap();
    let GrainWireMessage::CacheHint(decoded_passivated) =
        GrainWireMessage::decode_etf(&passivated_wire).unwrap()
    else {
        panic!("expected CacheHint");
    };
    assert!(peer_cache.apply_cache_hint(&decoded_passivated));
    assert!(peer_cache.directory().lookup(&key).is_none());

    // 2. Planned live handoff (`> 64 KiB` state = 150 KiB -> 3 chunks <= 64 KiB each) +
    //    `ForwardingBuffer` pre-handoff FIFO messages vs direct `Epoch N+1` arrivals!
    let mut forwarder: ForwardingBuffer<Vec<u8>> = ForwardingBuffer::new();
    forwarder.begin_freeze();
    // Envelopes arriving on source n1 *while* snapshot/handoff is freezing:
    assert!(forwarder.route_incoming(b"pre-1".to_vec()).is_ok());
    assert!(forwarder.route_incoming(b"pre-2".to_vec()).is_ok());

    let large_state: Vec<u8> = (0..(150 * 1024)).map(|i| (i % 251) as u8).collect();
    let blake3 = [0xAB_u8; 32];
    let pre_handoff = forwarder.finish_live_handoff_snapshot(
        key.clone(),
        n2.node_slot,
        RawWord::pid(909, 0),
        GrainEpoch(5),
    );
    let frames = handoff_frames(&key, &large_state, Some(blake3), &pre_handoff);
    let move_hint = GrainCacheHint::GrainMoved {
        key: key.clone(),
        new_node: n2.node.clone(),
        new_node_slot: n2.node_slot,
        new_creation: n2.creation,
        new_pid: RawWord::pid(909, 0),
        new_epoch: GrainEpoch(5),
        schema: 2,
    };

    // `{grain_moved, ...}` redirects peer directory cache immediately to n2 / pid 909 / epoch 5!
    let move_wire = GrainWireMessage::CacheHint(move_hint).encode_etf().unwrap();
    let GrainWireMessage::CacheHint(decoded_move) =
        GrainWireMessage::decode_etf(&move_wire).unwrap()
    else {
        panic!("expected GrainMoved");
    };
    assert!(peer_cache.apply_cache_hint(&decoded_move));
    let redirected = peer_cache.directory().lookup(&key).expect("redirected");
    assert_eq!(redirected.node_slot, 2);
    assert_eq!(redirected.pid, RawWord::pid(909, 0));
    assert_eq!(redirected.epoch, GrainEpoch(5));

    // Round-trip every HandoffFrame over ETF wire bytes, verifying every StateChunk <= 64 KiB,
    // AND inject direct `Epoch 5` envelopes on target BEFORE `HandoffFlushed` arrives!
    let wire_frames: Vec<Vec<u8>> = frames
        .into_iter()
        .map(|f| {
            if let dreamvm_cluster::grain_dist::HandoffFrame::StateChunk { data, .. } = &f {
                assert!(data.len() <= MAX_TELEPORT_CHUNK_BYTES);
            }
            GrainWireMessage::Handoff(f).encode_etf().unwrap()
        })
        .collect();
    // 1 Begin + 3 StateChunks (64K + 64K + 22K) + 2 ForwardedEnvelopes + 1 HandoffFlushed = 7 frames.
    assert_eq!(wire_frames.len(), 7);

    let GrainWireMessage::Handoff(first_frame) =
        GrainWireMessage::decode_etf(&wire_frames[0]).unwrap()
    else {
        panic!("expected BeginHandoff");
    };
    let mut target_session = TargetHandoffSession::begin(&first_frame).unwrap();

    let mut final_output = None;
    for raw_frame in &wire_frames[1..] {
        let GrainWireMessage::Handoff(decoded) = GrainWireMessage::decode_etf(raw_frame).unwrap()
        else {
            panic!("expected Handoff frame");
        };
        if let Some(done) = target_session.accept_frame(decoded).unwrap() {
            final_output = Some(done);
        }
    }
    // The flush hands the reassembled state out once: the same flush again is refused.
    let GrainWireMessage::Handoff(flushed) =
        GrainWireMessage::decode_etf(wire_frames.last().unwrap()).unwrap()
    else {
        panic!("expected HandoffFlushed");
    };
    assert!(matches!(flushed, HandoffFrame::HandoffFlushed { .. }));
    assert!(target_session.accept_frame(flushed).is_err());

    let (reassembled, ordered_envelopes) = final_output.expect("HandoffFlushed must complete");
    assert_eq!(reassembled.key, key);
    assert_eq!(reassembled.from_epoch, GrainEpoch(4));
    assert_eq!(reassembled.new_epoch, GrainEpoch(5));
    assert_eq!(reassembled.code_blake3_hash, Some(blake3));
    assert_eq!(reassembled.state_bytes, large_state);
    assert_eq!(
        ordered_envelopes,
        vec![b"pre-1".to_vec(), b"pre-2".to_vec()],
        "pre-handoff FIFO envelopes must release in exact causal order"
    );
}

#[test]
fn availability_respects_configured_lease_ttl_on_silent_partition() {
    let n1 = member("n1@127.0.0.1", 1, 1);
    let n2 = member("n2@127.0.0.1", 1, 2);
    let n3 = member("n3@127.0.0.1", 1, 3);

    let c1 = ClusterGrainCoordinator::new(
        n1.clone(),
        [n1.node.clone(), n2.node.clone(), n3.node.clone()],
        1_000,
    );
    c1.update_membership([n1.clone(), n2.clone(), n3.clone()]);
    assert!(renew_lease(&c1, &n2, 1_000));
    c1.set_lease_ttl(Duration::from_millis(100));
    assert_eq!(c1.lease_ttl(), Duration::from_millis(100));

    let key = GrainKey::from_static("cart", "avail-ttl-1");

    // Within the configured 100ms lease window, Availability stays on the Primary timeline.
    assert_eq!(
        c1.check_turn_admission(&key, PartitionPolicy::Availability, 1_100),
        Ok(TurnExecutionMode::Primary)
    );

    // After 150ms without renewal (> 100ms configured TTL, well under 5s DEFAULT_LEASE_TTL),
    // silent partition must enter MinorityBranch even before nodedown drops live_voters.
    let mode = c1
        .check_turn_admission(&key, PartitionPolicy::Availability, 1_150)
        .expect("availability admission");
    assert_eq!(
        mode,
        TurnExecutionMode::MinorityBranch,
        "expected MinorityBranch after configured lease_ttl elapsed, got {mode:?}"
    );
    let gen_before_heal = c1.partition_generation();

    // Renewing majority quorum via heartbeat restores Primary admission and advances partition_generation.
    let hb = c1.build_lease_heartbeat(1_200, Vec::new());
    let c2 = ClusterGrainCoordinator::new(
        n2.clone(),
        [n1.node.clone(), n2.node.clone(), n3.node.clone()],
        1_200,
    );
    c2.update_membership([n1.clone(), n2.clone()]);
    let ack = c2
        .handle_lease_heartbeat(&hb, Vec::new())
        .expect("voter ack");
    assert!(c1.record_lease_acks(&[ack], 1_200));
    assert_eq!(c1.partition_generation(), gen_before_heal + 1);
    assert_eq!(
        c1.check_turn_admission(&key, PartitionPolicy::Availability, 1_250),
        Ok(TurnExecutionMode::Primary)
    );
}

/// A move hint reports that it was admitted only when the directory now holds exactly the
/// moved residence: a cached residence on another node at the same epoch and PID keeps its
/// place, and the hint says so.
#[test]
fn equal_epoch_move_hint_for_another_node_is_rejected() {
    let n1 = member("n1@127.0.0.1", 1, 1);
    let cache = ClusterGrainCoordinator::new(n1.clone(), [n1.node.clone()], 500);
    let key = GrainKey::from_static("room", "lobby-9");
    let on_c = GrainResidence {
        pid: RawWord::pid(77, 0),
        node_slot: 3,
        creation: 1,
        epoch: GrainEpoch(5),
        schema: 1,
    };
    cache.directory().insert_or_adopt(key.clone(), on_c);
    let moved_to = |node_slot: u32, new_node: &str| GrainCacheHint::GrainMoved {
        key: key.clone(),
        new_node: NodeName::parse(new_node).unwrap(),
        new_node_slot: node_slot,
        new_creation: 1,
        new_pid: on_c.pid,
        new_epoch: on_c.epoch,
        schema: 1,
    };

    assert!(!cache.apply_cache_hint(&moved_to(2, "b@127.0.0.1")));
    assert_eq!(cache.directory().lookup(&key), Some(on_c));
    assert!(
        cache.apply_cache_hint(&moved_to(3, "c@127.0.0.1")),
        "the same residence"
    );
}

/// A lease round renews from when it started, however late its answers are counted, and
/// finding the voters again after losing them restores nothing without one.
#[test]
fn the_lease_runs_from_the_round_and_not_from_discovery() {
    let n1 = member("n1@127.0.0.1", 1, 1);
    let n2 = member("n2@127.0.0.1", 1, 2);
    let ttl = Duration::from_millis(100);
    let c1 = ClusterGrainCoordinator::new(n1.clone(), [n1.node.clone(), n2.node.clone()], 1_000);
    c1.update_membership([n2.clone()]);
    assert!(!c1.quorum().is_lease_valid(ttl, 1_000));

    let beat = c1.build_lease_heartbeat(1_000, Vec::new());
    let ack = ClusterGrainCoordinator::new(n2.clone(), [], 0)
        .handle_lease_heartbeat(&beat, Vec::new())
        .unwrap();
    assert!(c1.record_lease_acks(&[ack], 1_090));
    assert!(c1.quorum().is_lease_valid(ttl, 1_100));
    assert!(!c1.quorum().is_lease_valid(ttl, 1_101));

    assert!(renew_lease(&c1, &n2, 1_200));
    c1.update_membership([]);
    c1.update_membership([n2.clone()]);
    assert!(!c1.quorum().is_lease_valid(ttl, 1_200));
    let voter = ClusterGrainCoordinator::new(n2.clone(), [], 0);
    let answer_round = || {
        let beat = c1.build_lease_heartbeat(1_200, Vec::new());
        voter.handle_lease_heartbeat(&beat, Vec::new()).unwrap()
    };
    let late = answer_round();
    let ack = answer_round();
    assert!(
        !c1.record_lease_acks(&[late], 1_200),
        "an answer to an earlier round of the same millisecond"
    );
    assert!(c1.record_lease_acks(&[ack], 1_200));
}

/// A majority that answers after its round's lease has run out renews nothing, and does not
/// end the node's partition.
#[test]
fn a_majority_later_than_its_lease_renews_nothing() {
    let n1 = member("n1@127.0.0.1", 1, 1);
    let n2 = member("n2@127.0.0.1", 1, 2);
    let c1 = ClusterGrainCoordinator::new(n1.clone(), [n1.node.clone(), n2.node.clone()], 1_000);
    c1.update_membership([n2.clone()]);
    c1.set_lease_ttl(Duration::from_millis(30));
    let generation = c1.partition_generation();
    let beat = c1.build_lease_heartbeat(1_000, Vec::new());
    let ack = ClusterGrainCoordinator::new(n2, [], 0)
        .handle_lease_heartbeat(&beat, Vec::new())
        .unwrap();
    assert!(!c1.record_lease_acks(std::slice::from_ref(&ack), 1_031));
    assert!(!c1.quorum().is_lease_valid(c1.lease_ttl(), 1_031));
    assert_eq!(c1.partition_generation(), generation);
    assert!(c1.record_lease_acks(&[ack], 1_030), "its last millisecond");
    assert_eq!(c1.partition_generation(), generation + 1);
}

/// A refresh that started first and finishes last found an older membership, and neither
/// its ring nor its voter count replaces the newer one.
#[test]
fn a_refresh_that_finishes_out_of_order_is_discarded() {
    let n1 = member("n1@127.0.0.1", 1, 1);
    let n2 = member("n2@127.0.0.1", 1, 2);
    let c1 = ClusterGrainCoordinator::new(n1.clone(), [n1.node.clone(), n2.node.clone()], 0);
    let older = c1.begin_membership_refresh();
    let newer = c1.begin_membership_refresh();
    let view = c1.apply_membership(newer, [n2.clone()]);
    assert!(renew_lease(&c1, &n2, 5));
    assert_eq!(c1.apply_membership(older, []), view);
    assert_eq!(c1.current_ring().members(), &[n1, n2]);
    assert!(c1.quorum().has_quorum());
}

/// Two nodes whose names hash to the same slot, in incarnations with the same number, keep
/// directory entries of their own.
#[test]
fn nodes_reporting_the_same_slot_are_told_apart() {
    let local = member("a@127.0.0.1", 1, 7);
    let coord = ClusterGrainCoordinator::new(local.clone(), [local.node.clone()], 0);
    let same_slot = ["b@127.0.0.1", "c@127.0.0.1"].map(|name| member(name, 1, 7));
    coord.update_membership(same_slot.clone());
    let ring = coord.current_ring();
    for peer in &same_slot {
        let key = GrainKey::from_static("room", peer.node.as_str());
        assert!(coord.apply_cache_hint(&GrainCacheHint::GrainMoved {
            key: key.clone(),
            new_node: peer.node.clone(),
            new_node_slot: peer.node_slot,
            new_creation: peer.creation,
            new_pid: RawWord::pid(9, 0),
            new_epoch: GrainEpoch(2),
            schema: 1,
        }));
        let cached = coord.directory().lookup(&key).unwrap();
        let routed = ring.member_at(cached.node_slot, cached.creation).unwrap();
        assert_eq!(routed.node, peer.node);
        let probe = coord.build_residence_probe(key);
        assert_eq!(coord.handle_residence_probe(&probe).residence, None);
    }
}
