#![allow(missing_docs)]

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Barrier, Mutex, RwLock};
use std::time::Duration;

use dreamvm_core_actor::grain::{
    ActivationSemaphore, ArbiterShard, BranchId, BranchMeta, BranchRecord, CancelReceipt, ChainId,
    DedupAdmission, DedupKey, DurabilityMode, EffectStep, FS_WAL_SHARDS, FaultAction, FaultOp,
    ForwarderReply, ForwardingBuffer, FsWalConfig, FsWalGrainStore, GrainDirectory, GrainEpoch,
    GrainError, GrainKey, GrainOptions, GrainResidence, GrainStorageAdapter, HandoffTargetBuffer,
    InFlightDedup, InMemoryGrainStore, JournalFilter, JournalRecord, JournalReplayCursor,
    JournalTurnKind, ListKeysPage, LoadedGrainRecord, MAX_COALESCED_WAITERS, PartitionPolicy,
    PassivationOutcome, PublishedClusterView, QuorumLease, ReentrancyGate, ReentrancyPolicy,
    ReminderId, ReminderLeaseToken, ReminderRecord, ReminderSchedule, ReminderScheduler,
    RequestDedupRing, RequestId, RewriteLoadOutcome, SnapshotPayloadKind, SnapshotRecord,
    StaleEpoch, StatelessWorkerPool, StorageError, StoreId, build_snapshot_record,
    filter_should_journal, reminder_occurrence_id, wake_with_schema_upcast,
};
use dreamvm_core_word::RawWord;
use erly_symbols::Atom;

struct TempDirGuard(PathBuf);

#[test]
fn grain_directory_keeps_the_first_residence_at_an_epoch() {
    let directory = GrainDirectory::new();
    let key = GrainKey::from_static("directory", b"key");
    let original = GrainResidence {
        pid: RawWord::local_pid(0, 1, 1),
        node_slot: 1,
        creation: 2,
        epoch: GrainEpoch(10),
        schema: 3,
    };
    let conflicting = GrainResidence {
        pid: RawWord::local_pid(0, 1, 2),
        node_slot: 2,
        creation: 3,
        schema: 4,
        ..original
    };
    assert_eq!(directory.insert_or_adopt(key.clone(), original), original);
    assert_eq!(directory.insert_or_adopt(key.clone(), original), original);
    assert_eq!(
        directory.insert_or_adopt(key.clone(), conflicting),
        original
    );
    assert_eq!(directory.lookup(&key), Some(original));
    let newer = GrainResidence {
        epoch: GrainEpoch(11),
        ..conflicting
    };
    assert_eq!(directory.insert_or_adopt(key.clone(), newer), newer);
    assert_eq!(directory.lookup(&key), Some(newer));

    // An activation is recorded only with a newer epoch, and only once it is published.
    assert!(!directory.publish_residence(&key, original, || panic!("superseded")));
    let newest = GrainResidence {
        epoch: GrainEpoch(12),
        ..original
    };
    assert!(!directory.publish_residence(&key, newest, || false));
    assert_eq!(directory.lookup(&key), Some(newer));
    assert!(directory.publish_residence(&key, newest, || true));
    assert_eq!(directory.lookup(&key), Some(newest));
}

#[test]
fn repeated_live_handoff_completion_preserves_the_stub_queue_and_route() {
    let key = GrainKey::from_static("handoff", b"key");
    let target = RawWord::local_pid(0, 1, 1);
    let mut source = ForwardingBuffer::new();
    source.begin_freeze();
    source.route_incoming("before").unwrap();
    assert_eq!(
        source.finish_live_handoff_snapshot(key.clone(), 2, target, GrainEpoch(3)),
        ["before"]
    );
    source.route_incoming("after-1").unwrap();
    source.route_incoming("after-2").unwrap();
    let route = source.stub_reply();
    assert!(
        source
            .finish_live_handoff_snapshot(key, 3, target, GrainEpoch(4))
            .is_empty()
    );
    assert_eq!(source.stub_reply(), route);
    assert_eq!(source.drain_stub_queue(), ["after-1", "after-2"]);
}

impl TempDirGuard {
    fn new(prefix: &str) -> Self {
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let base = std::env::temp_dir();
        fs::create_dir_all(&base).expect("ensure temp dir root exists");
        let pid = std::process::id();
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = base.join(format!("dreamvm_grain_test_{prefix}_{pid}_{nanos}_{id}"));
        fs::create_dir(&dir).expect("create temp dir exclusively");
        Self(dir)
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn assert_epoch_fencing_contract(store: &dyn GrainStorageAdapter) {
    let key = GrainKey::from_type_str("ledger", b"acct-1").expect("valid key");

    let loaded1 = store.fence_bump_and_load(&key, 0).expect("first wake");
    assert_eq!(loaded1.epoch, 1);

    // Epoch 2 activation steals fence ownership.
    let loaded2 = store.fence_bump_and_load(&key, 0).expect("second wake");
    assert_eq!(loaded2.epoch, 2);

    // Every write attempted by stale zombie Epoch 1 must immediately fail with StaleEpoch.
    let stale_snap = SnapshotRecord {
        epoch: 1,
        last_turn_seq: 1,
        schema: 1,
        payload_kind: SnapshotPayloadKind::OpaqueBytes,
        bytes: b"zombie".to_vec(),
        dedup_entries: Vec::new(),
    };
    let err = store
        .put_snapshot(&key, 1, &stale_snap, 1)
        .expect_err("stale put_snapshot must fail");
    assert_eq!(
        err,
        StorageError::StaleEpoch(StaleEpoch {
            attempted_epoch: 1,
            current_epoch: 2,
        })
    );

    let err = store
        .append_journal(
            &key,
            1,
            &[JournalRecord::TurnStart {
                turn_seq: 1,
                schema: 1,
                request_id: None,
                kind: JournalTurnKind::Call,
                payload: b"zombie_call".to_vec(),
            }],
        )
        .expect_err("stale append_journal must fail");
    assert!(matches!(err, StorageError::StaleEpoch(_)));

    let rem_id = ReminderId(99);
    let rem = ReminderRecord {
        reminder_id: rem_id,
        name: "stale".into(),
        schedule: ReminderSchedule::OneShot { due_epoch_ms: 500 },
        payload: b"p".to_vec(),
    };
    let err = store
        .put_reminder(&key, 1, &rem)
        .expect_err("stale put_reminder must fail");
    assert!(matches!(err, StorageError::StaleEpoch(_)));

    // Current Epoch 2 succeeds cleanly.
    store
        .put_reminder(&key, 2, &rem)
        .expect("epoch 2 put_reminder");
    let err = store
        .ack_or_advance_reminder(&key, 1, rem_id, 500, None)
        .expect_err("stale ack_or_advance_reminder must fail");
    assert!(matches!(err, StorageError::StaleEpoch(_)));
    assert!(
        store
            .ack_or_advance_reminder(&key, 2, rem_id, 500, None)
            .expect("epoch 2 ack_or_advance_reminder")
    );
}

#[test]
fn stale_epoch_zombie_kill_on_in_memory_and_fs_wal() {
    let mem_store = InMemoryGrainStore::new();
    assert_epoch_fencing_contract(&mem_store);

    // Verify fault injection on InMemoryGrainStore.
    let key = GrainKey::from_static("faulted", b"k1");
    let loaded = mem_store.fence_bump_and_load(&key, 0).expect("load");
    mem_store.faults().inject(
        Some(FaultOp::PutSnapshot),
        Some(key.clone()),
        1,
        FaultAction::FailIo("disk full".into()),
    );
    let snap = SnapshotRecord {
        epoch: loaded.epoch,
        last_turn_seq: 0,
        schema: 1,
        payload_kind: SnapshotPayloadKind::OpaqueBytes,
        bytes: b"v1".to_vec(),
        dedup_entries: Vec::new(),
    };
    assert_eq!(
        mem_store.put_snapshot(&key, loaded.epoch, &snap, 0),
        Err(StorageError::InjectedFault("disk full".into()))
    );

    let dir = TempDirGuard::new("fencing");
    let fs_store = FsWalGrainStore::open(&dir.0).expect("open fs wal");
    assert_epoch_fencing_contract(&fs_store);
}

#[test]
fn fs_wal_torn_tail_recovery_and_compaction_on_prune() {
    let dir = TempDirGuard::new("torn_tail");
    let key = GrainKey::from_static("workflow", b"wf-42");

    {
        let store = FsWalGrainStore::open_with_config(
            &dir.0,
            FsWalConfig {
                fsync_on_write: false,
            },
        )
        .expect("open store");
        let loaded = store.fence_bump_and_load(&key, 0).expect("bump");
        assert_eq!(loaded.epoch, 1);

        store
            .append_journal(
                &key,
                1,
                &[
                    JournalRecord::TurnStart {
                        turn_seq: 1,
                        schema: 1,
                        request_id: Some(RequestId(1001)),
                        kind: JournalTurnKind::Call,
                        payload: vec![1; 2048],
                    },
                    JournalRecord::TurnCommit {
                        turn_seq: 1,
                        reply_bytes: b"ok-1".to_vec(),
                    },
                    JournalRecord::TurnStart {
                        turn_seq: 2,
                        schema: 1,
                        request_id: Some(RequestId(1002)),
                        kind: JournalTurnKind::Call,
                        payload: b"step-2".to_vec(),
                    },
                    JournalRecord::TurnCommit {
                        turn_seq: 2,
                        reply_bytes: b"ok-2".to_vec(),
                    },
                ],
            )
            .expect("append turns");

        // Append partial/corrupt torn frame at tail of this shard's wal.log.
        let shard_idx = key.shard_index(FS_WAL_SHARDS);
        let wal_path = dir.0.join(format!("shard_{shard_idx:02}")).join("wal.log");
        let mut f = OpenOptions::new()
            .append(true)
            .open(&wal_path)
            .expect("open wal");
        f.write_all(b"GWAL\x03\x00\x00\x00\x10\x00\x00\x00\xde\xad\xbe\xeftruncated")
            .expect("append torn tail");
    }

    // Reopen recovers valid frames cleanly and truncates torn tail.
    let reopened = FsWalGrainStore::open(&dir.0).expect("reopen after torn tail");
    let loaded = reopened.fence_bump_and_load(&key, 0).expect("reload");
    assert_eq!(loaded.epoch, 2);
    assert_eq!(loaded.journal.len(), 4);

    // Append turn 3, then snapshot and prune through turn 2 -> triggers WAL compaction.
    reopened
        .append_journal(
            &key,
            2,
            &[
                JournalRecord::TurnStart {
                    turn_seq: 3,
                    schema: 1,
                    request_id: Some(RequestId(1003)),
                    kind: JournalTurnKind::Cast,
                    payload: b"step-3".to_vec(),
                },
                JournalRecord::TurnCommit {
                    turn_seq: 3,
                    reply_bytes: b"ok-3".to_vec(),
                },
            ],
        )
        .expect("append turn 3");

    let mut ring = RequestDedupRing::new(16);
    ring.record(DedupKey::Call(RequestId(1001)), Arc::from(&b"ok-1"[..]));
    ring.record(DedupKey::Call(RequestId(1002)), Arc::from(&b"ok-2"[..]));
    let snap = build_snapshot_record(
        GrainEpoch(2),
        2,
        1,
        SnapshotPayloadKind::OpaqueBytes,
        b"state-at-2".to_vec(),
        &ring,
    );
    let before = reopened.wal_file_len(&key).expect("WAL length");
    reopened
        .put_snapshot(&key, 2, &snap, 2)
        .expect("put_snapshot");
    assert!(reopened.wal_file_len(&key).expect("WAL length") < before);

    drop(reopened);
    let after_compact = FsWalGrainStore::open(&dir.0).expect("reopen compacted");
    let reloaded = after_compact.fence_bump_and_load(&key, 0).expect("load");
    assert_eq!(reloaded.epoch, 3);
    assert_eq!(reloaded.snapshot.expect("snap").bytes, b"state-at-2");
    assert_eq!(reloaded.journal.len(), 2);
    assert_eq!(reloaded.journal[0].turn_seq(), 3);
}

#[test]
fn deterministic_effect_completion_replay_resumes_at_step_k_plus_1() {
    let store = InMemoryGrainStore::new();
    let key = GrainKey::from_static("saga", b"order-77");
    let loaded1 = store.fence_bump_and_load(&key, 0).expect("wake 1");
    let epoch1 = loaded1.epoch;

    // Simulate turn 1 running effects 0 and 1, then crashing before effect 2 and TurnCommit.
    store
        .append_journal(
            &key,
            epoch1,
            &[
                JournalRecord::TurnStart {
                    turn_seq: 1,
                    schema: 1,
                    request_id: Some(RequestId(777)),
                    kind: JournalTurnKind::Call,
                    payload: b"checkout".to_vec(),
                },
                JournalRecord::EffectCompletion {
                    turn_seq: 1,
                    effect_idx: 0,
                    result_bytes: b"reserved_inventory".to_vec(),
                },
                JournalRecord::EffectCompletion {
                    turn_seq: 1,
                    effect_idx: 1,
                    result_bytes: b"authorized_card".to_vec(),
                },
            ],
        )
        .expect("append partial turn");

    // Crash and wake on Epoch 2.
    let loaded2 = store.fence_bump_and_load(&key, 0).expect("wake 2");
    let epoch2 = GrainEpoch(loaded2.epoch);
    assert_eq!(epoch2.as_u64(), 2);

    let (mut cursor, mut dedup_ring) =
        JournalReplayCursor::from_loaded(&loaded2, 64).expect("cursor");
    assert!(cursor.is_replaying());
    let turn = cursor
        .begin_next_replay_turn()
        .unwrap()
        .expect("interrupted turn");
    assert_eq!(turn.turn_seq, 1);

    let live_invocations = AtomicUsize::new(0);
    // Effect 0 replays deterministically without calling live closure.
    let r0 = cursor
        .run_or_replay_effect(&key, epoch2, DurabilityMode::Journal, &store, || {
            live_invocations.fetch_add(1, Ordering::Relaxed);
            Ok(b"WRONG".to_vec())
        })
        .expect("effect 0");
    assert_eq!(r0, b"reserved_inventory");
    assert!(cursor.is_replaying());

    // Effect 1 replays deterministically; right after k=1 is consumed, is_replaying() flips false!
    let r1 = cursor
        .run_or_replay_effect(&key, epoch2, DurabilityMode::Journal, &store, || {
            live_invocations.fetch_add(1, Ordering::Relaxed);
            Ok(b"WRONG".to_vec())
        })
        .expect("effect 1");
    assert_eq!(r1, b"authorized_card");
    assert!(
        !cursor.is_replaying(),
        "is_replaying must flip false right before step k + 1"
    );

    // Step k + 1 (effect_idx = 2) runs live and writes EffectCompletion to storage!
    let r2 = cursor
        .run_or_replay_effect(&key, epoch2, DurabilityMode::Journal, &store, || {
            live_invocations.fetch_add(1, Ordering::Relaxed);
            Ok(b"shipped_label_9".to_vec())
        })
        .expect("effect 2 live");
    assert_eq!(r2, b"shipped_label_9");
    assert_eq!(live_invocations.load(Ordering::Relaxed), 1);

    cursor
        .finish_turn(
            &key,
            epoch2,
            DurabilityMode::Journal,
            &store,
            b"checkout_done",
        )
        .expect("commit resumed turn");
    if let Some(req_id) = turn.request_id {
        dedup_ring.record(DedupKey::Call(req_id), Arc::from(&b"checkout_done"[..]));
    }

    // Wake 3 sees turn 1 committed, RequestId(777) deduplicated, and the live
    // effect's completion record persisted with its exact payload.
    let loaded3 = store.fence_bump_and_load(&key, 0).expect("wake 3");
    assert!(
        loaded3.journal.iter().any(|r| matches!(r,
            JournalRecord::EffectCompletion { turn_seq: 1, effect_idx: 2, result_bytes }
            if result_bytes == b"shipped_label_9"
        )),
        "the resumed turn's live effect persisted its completion record"
    );
    let (_, dedup3) = JournalReplayCursor::from_loaded(&loaded3, 64).expect("wake 3 cursor");
    assert_eq!(
        dedup3
            .peek(DedupKey::Call(RequestId(777)))
            .map(|a| a.as_ref()),
        Some(&b"checkout_done"[..])
    );

    // JournalFilter::CallsAndRemindersOnly skips volatile casts while journaling calls & reminders.
    assert!(filter_should_journal(
        DurabilityMode::Journal,
        JournalFilter::CallsAndRemindersOnly,
        JournalTurnKind::Call
    ));
    assert!(filter_should_journal(
        DurabilityMode::Journal,
        JournalFilter::CallsAndRemindersOnly,
        JournalTurnKind::Reminder
    ));
    assert!(!filter_should_journal(
        DurabilityMode::Journal,
        JournalFilter::CallsAndRemindersOnly,
        JournalTurnKind::Cast
    ));
}

#[test]
fn request_id_in_flight_coalescing_and_post_prune_snapshot_dedup() {
    let dir = TempDirGuard::new("dedup");
    let store = FsWalGrainStore::open(&dir.0).expect("open");
    let key = GrainKey::from_static("payments", b"p-1");
    let loaded = store.fence_bump_and_load(&key, 0).expect("wake");
    let req_id = RequestId(4242);

    let ring = Arc::new(Mutex::new(RequestDedupRing::new(256)));
    let inflight = Arc::new(Mutex::new(InFlightDedup::<
        std::sync::mpsc::Sender<Result<Arc<[u8]>, GrainError>>,
    >::new()));
    let exec_count = Arc::new(AtomicUsize::new(0));
    let start_barrier = Arc::new(Barrier::new(4));

    std::thread::scope(|s| {
        for _ in 0..4 {
            let ring = Arc::clone(&ring);
            let inflight = Arc::clone(&inflight);
            let exec_count = Arc::clone(&exec_count);
            let start_barrier = Arc::clone(&start_barrier);
            s.spawn(move || {
                let (tx, rx) = std::sync::mpsc::channel();
                let admission = {
                    let mut r = ring.lock().expect("ring");
                    let mut inf = inflight.lock().expect("inflight");
                    inf.admit_or_coalesce_with(&mut r, req_id, tx, |_| false, &mut Vec::new())
                        .expect("under the waiter cap")
                };
                start_barrier.wait();
                match admission {
                    DedupAdmission::ExecutePrimary => {
                        exec_count.fetch_add(1, Ordering::SeqCst);
                        let outcome = Ok(Arc::<[u8]>::from(&b"tx_ok"[..]));
                        let waiters = {
                            let mut r = ring.lock().expect("ring");
                            let mut inf = inflight.lock().expect("inflight");
                            inf.complete(&mut r, req_id, &outcome)
                        };
                        for w in waiters {
                            let _ = w.send(outcome.clone());
                        }
                        assert_eq!(
                            rx.recv().expect("recv").expect("primary").as_ref(),
                            b"tx_ok"
                        );
                    }
                    DedupAdmission::CoalescedInFlight => {
                        assert_eq!(
                            rx.recv().expect("recv").expect("coalesced").as_ref(),
                            b"tx_ok"
                        );
                    }
                    DedupAdmission::CachedHit(hit) => {
                        assert_eq!(hit.as_ref(), b"tx_ok");
                    }
                }
            });
        }
    });
    assert_eq!(
        exec_count.load(Ordering::SeqCst),
        1,
        "concurrent RequestId retries must coalesce onto 1 execution"
    );

    // Persist snapshot + prune journal completely, then reload across restart.
    let snap = {
        let r = ring.lock().expect("ring");
        build_snapshot_record(
            GrainEpoch(loaded.epoch),
            10,
            1,
            SnapshotPayloadKind::OpaqueBytes,
            b"snap".to_vec(),
            &r,
        )
    };
    store
        .put_snapshot(&key, loaded.epoch, &snap, 10)
        .expect("snapshot");

    drop(store);
    let reopened = FsWalGrainStore::open(&dir.0).expect("reopen");
    let reloaded = reopened.fence_bump_and_load(&key, 0).expect("reload");
    let (_, mut post_ring) = JournalReplayCursor::from_loaded(&reloaded, 256).expect("replay");
    let mut inf = InFlightDedup::<()>::new();
    assert_eq!(
        inf.admit_or_coalesce_with(&mut post_ring, req_id, (), |()| false, &mut Vec::new()),
        Ok(DedupAdmission::CachedHit(Arc::from(&b"tx_ok"[..])))
    );
}

#[test]
fn reentrancy_none_call_chain_and_interleave_admission() {
    // 1. ReentrancyPolicy::None queues even matching ChainId calls FIFO.
    let mut none_gate = ReentrancyGate::new(ReentrancyPolicy::None);
    let c1 = Some(ChainId(1));
    assert_eq!(none_gate.try_admit(c1, "turn1"), Some("turn1"));
    assert_eq!(none_gate.begin_suspend(c1), None);
    assert_eq!(none_gate.try_admit(c1, "reentrant_blocked"), None);
    none_gate.end_suspend(c1);
    assert_eq!(none_gate.complete_turn(), Some("reentrant_blocked"));

    // 2. CallChain: A(c1) -> B -> A(c1) bypasses external c2 while c2 waits FIFO.
    let mut cc_gate = ReentrancyGate::new(ReentrancyPolicy::CallChain);
    let c2 = Some(ChainId(2));
    assert_eq!(cc_gate.try_admit(c1, "A_outer"), Some("A_outer"));
    assert_eq!(cc_gate.begin_suspend(c1), None);
    assert_eq!(cc_gate.try_admit(c2, "external_c2"), None);
    assert_eq!(
        cc_gate.try_admit(c1, "B_to_A_callback"),
        Some("B_to_A_callback")
    );
    // Nested suspension inside callback (A -> B -> C -> A on same chain).
    assert_eq!(cc_gate.begin_suspend(c1), None);
    assert_eq!(
        cc_gate.try_admit(c1, "C_to_A_nested"),
        Some("C_to_A_nested")
    );
    assert_eq!(cc_gate.complete_turn(), None);
    cc_gate.end_suspend(c1);
    assert_eq!(cc_gate.complete_turn(), None);
    cc_gate.end_suspend(c1);
    assert_eq!(cc_gate.complete_turn(), Some("external_c2"));
    assert_eq!(cc_gate.complete_turn(), None);

    // 3. Interleave admits queued envelopes once active turn suspends.
    let mut int_gate = ReentrancyGate::new(ReentrancyPolicy::Interleave);
    assert_eq!(int_gate.try_admit(None, "t1"), Some("t1"));
    assert_eq!(int_gate.try_admit(None, "t2"), None);
    assert_eq!(int_gate.begin_suspend(None), Some("t2"));
}

#[test]
fn durable_reminders_oneshot_repeating_failover_and_stale_epoch() {
    let dir = TempDirGuard::new("reminders");
    let store = FsWalGrainStore::open(&dir.0).expect("open");
    let key = GrainKey::from_static("billing", b"sub-9");
    let loaded = store.fence_bump_and_load(&key, 0).expect("wake 1");
    let epoch1 = GrainEpoch(loaded.epoch);

    let r_once = ReminderId(10);
    let r_rep = ReminderId(20);
    let mut sched = ReminderScheduler::new();
    sched
        .register_and_persist(
            &store,
            key.clone(),
            epoch1,
            ReminderRecord {
                reminder_id: r_once,
                name: "trial_end".into(),
                schedule: ReminderSchedule::OneShot { due_epoch_ms: 500 },
                payload: b"end".to_vec(),
            },
        )
        .expect("register once");
    sched
        .register_and_persist(
            &store,
            key.clone(),
            epoch1,
            ReminderRecord {
                reminder_id: r_rep,
                name: "invoice".into(),
                schedule: ReminderSchedule::Repeating {
                    next_due_epoch_ms: 300,
                    interval_ms: 250,
                },
                payload: b"bill".to_vec(),
            },
        )
        .expect("register repeating");

    // Advance before due -> none.
    assert!(sched.poll_due(250).0.is_empty());

    // Rehydrate a fresh scheduler from the SAME store (no reopen, same epoch):
    // the persisted reminders come back with their deadlines intact.
    let mut sched2 = ReminderScheduler::new();
    let rehydrated = sched2
        .rehydrate_shard(
            &store,
            key.shard_index(FS_WAL_SHARDS),
            FS_WAL_SHARDS,
            |_| epoch1,
        )
        .expect("rehydrate");
    assert_eq!(rehydrated, 2);
    assert_eq!(sched2.peek_next_due_ms(), Some(300));

    let (due1, retries) = sched2.poll_due(300);
    assert!(retries.is_empty());
    assert_eq!(due1.len(), 1);
    assert_eq!(due1[0].reminder.reminder_id, r_rep);

    // Ack repeating -> advances next_due_epoch_ms to 300 + 250 = 550.
    sched2
        .ack_delivery(&store, &key, epoch1, r_rep, due1[0].lease)
        .expect("ack repeating");
    let (due2, retries) = sched2.poll_due(550);
    assert!(retries.is_empty());
    assert_eq!(due2.len(), 2); // r_once (500) and r_rep (550)
    assert_eq!(
        due2.iter()
            .map(|d| d.reminder.reminder_id)
            .collect::<Vec<_>>(),
        [r_once, r_rep],
        "the second poll returns both reminders in deadline order"
    );

    // Ack oneshot -> deleted from storage.
    sched2
        .ack_delivery(&store, &key, epoch1, r_once, due2[0].lease)
        .expect("ack oneshot");

    // Bump epoch to 2 -> stale epoch1 ack must fail with StaleEpoch!
    let loaded2 = store.fence_bump_and_load(&key, 0).expect("wake 2");
    assert_eq!(loaded2.epoch, 2);
    assert_eq!(loaded2.reminders.len(), 1);
    assert_eq!(loaded2.reminders[0].reminder_id, r_rep);
    let err = sched2
        .ack_delivery(&store, &key, epoch1, r_rep, due2[1].lease)
        .expect_err("stale reminder ack must fail");
    assert!(matches!(err, GrainError::StaleEpoch(_)));
}

#[test]
fn schema_upcast_newer_schema_refusal_pagination_and_availability_branches() {
    let store = InMemoryGrainStore::new();
    let key = GrainKey::from_static("doc", b"d-1");
    let loaded = store.fence_bump_and_load(&key, 0).expect("wake");
    let epoch = loaded.epoch;

    // Schema 1 snapshot + Schema 2 trailing journal entry -> wake under code schema 3.
    let snap = SnapshotRecord {
        epoch,
        last_turn_seq: 1,
        schema: 1,
        payload_kind: SnapshotPayloadKind::OpaqueBytes,
        bytes: b"v1:root".to_vec(),
        dedup_entries: Vec::new(),
    };
    store.put_snapshot(&key, epoch, &snap, 1).expect("put snap");
    store
        .append_journal(
            &key,
            epoch,
            &[JournalRecord::TurnStart {
                turn_seq: 2,
                schema: 2,
                request_id: None,
                kind: JournalTurnKind::Call,
                payload: b"v2:cmd".to_vec(),
            }],
        )
        .expect("append v2 entry");

    let loaded2 = store.fence_bump_and_load(&key, 0).expect("reload");

    // Older code (schema 0) refuses the newer schema-1 snapshot:
    let older_err = wake_with_schema_upcast(
        &loaded2,
        0,
        16,
        |_, _| unreachable!(),
        |_| Ok(Vec::<u8>::new()),
        |_, _| unreachable!(),
    )
    .expect_err("older code must reject newer schema");
    assert_eq!(older_err, GrainError::NewerSchema { stored: 1, code: 0 });

    // Missing upcast_entry fails loudly:
    let missing_entry_err = wake_with_schema_upcast(
        &loaded2,
        3,
        16,
        |s, b| Ok([b, format!("->v{}", s + 1).as_bytes()].concat()),
        |opt| Ok(opt.expect("snap").0),
        |from, _| {
            Err(GrainError::MissingJournalUpcast {
                from_schema: from,
                target_schema: 3,
            })
        },
    )
    .expect_err("missing upcast_entry");
    assert_eq!(
        missing_entry_err,
        GrainError::MissingJournalUpcast {
            from_schema: 2,
            target_schema: 3
        }
    );

    // Full multi-step upcast chain succeeds for both snapshot and trailing journal.
    let mut hydrated = wake_with_schema_upcast(
        &loaded2,
        3,
        16,
        |s, b| Ok([b, format!("->v{}", s + 1).as_bytes()].concat()),
        |opt| Ok(opt.expect("snap").0),
        |s, b| Ok([b, format!("->j{}", s + 1).as_bytes()].concat()),
    )
    .expect("upcast wake");
    assert_eq!(hydrated.state, b"v1:root->v2->v3");
    let j_turn = hydrated
        .cursor
        .begin_next_replay_turn()
        .unwrap()
        .expect("turn 2");
    assert_eq!(j_turn.schema, 3);
    assert_eq!(j_turn.payload, b"v2:cmd->j3");

    // Pagination + Availability branches.
    let g_type = Atom::from_static("doc");
    let key2 = GrainKey::new(g_type.clone(), b"d-2".to_vec());
    let key3 = GrainKey::new(g_type.clone(), b"d-3".to_vec());
    store.fence_bump_and_load(&key2, 0).expect("k2");
    store.fence_bump_and_load(&key3, 0).expect("k3");

    let page1 = store.list_keys_by_type(&g_type, 0, 2).expect("p1");
    assert_eq!(page1.keys.len(), 2);
    assert_eq!(page1.next_cursor, Some(2));
    assert_eq!(
        page1
            .keys
            .iter()
            .map(|k| k.grain_id.as_ref())
            .collect::<Vec<_>>(),
        [b"d-1".as_slice(), b"d-2"],
        "the first page holds the two lowest keys in sorted order"
    );
    let page2 = store.list_keys_by_type(&g_type, 2, 2).expect("p2");
    assert_eq!(page2.keys.len(), 1);
    assert_eq!(page2.next_cursor, None);
    assert_eq!(page2.keys[0].grain_id.as_ref(), b"d-3");

    let b_id = BranchId(555);
    let branch = BranchRecord {
        branch_id: b_id,
        origin_epoch: 0,
        schema: 3,
        snapshot: Some(snap),
        journal_entries: Vec::new(),
        meta: BranchMeta {
            branch_id: b_id,
            created_epoch_ms: 1234,
            node_name: "minority@n2".into(),
            creation: 7,
        },
    };
    store.put_branch(&key, &branch).expect("put_branch");
    assert_eq!(store.list_branches(&key).expect("list").len(), 1);

    // A merge of a branch that changed since it was read writes nothing.
    let mut stale = branch.clone();
    stale.schema = 2;
    assert_eq!(
        store.merge_branches(&key, 0, None, &[stale]),
        Err(StorageError::BranchChanged)
    );
    assert_eq!(store.list_branches(&key).expect("list").len(), 1);

    store
        .merge_branches(&key, 0, None, std::slice::from_ref(&branch))
        .expect("merge");
    assert!(store.list_branches(&key).expect("empty").is_empty());
    assert_eq!(
        store.put_branch(&key, &branch),
        Err(StorageError::BranchSealed)
    );
    assert_eq!(
        store.merge_branches(&key, 0, None, std::slice::from_ref(&branch)),
        Err(StorageError::BranchChanged)
    );
}

/// A branch merge commits its snapshot and seals its branch in one WAL frame, and the seal
/// survives reopening and compaction.
#[test]
fn wal_branch_merge_is_atomic_and_its_seal_survives_compaction() {
    let dir = TempDirGuard::new("branch_merge");
    let key = GrainKey::from_static("hits", b"api");
    let store = FsWalGrainStore::open(&dir.0).expect("open");
    let epoch = store.fence_bump_and_load(&key, 1).expect("fence").epoch;
    let snapshot = |seq: u64, bytes: &[u8]| SnapshotRecord {
        epoch,
        last_turn_seq: seq,
        schema: 1,
        payload_kind: SnapshotPayloadKind::OpaqueBytes,
        bytes: bytes.to_vec(),
        dedup_entries: Vec::new(),
    };
    let branch_id = BranchId(77);
    let branch = BranchRecord {
        branch_id,
        origin_epoch: epoch,
        schema: 1,
        snapshot: None,
        journal_entries: Vec::new(),
        meta: BranchMeta {
            branch_id,
            created_epoch_ms: 1,
            node_name: "cut@n3".into(),
            creation: 1,
        },
    };
    store.put_branch(&key, &branch).expect("branch");
    store
        .merge_branches(
            &key,
            epoch,
            Some((&snapshot(1, b"merged"), 1)),
            std::slice::from_ref(&branch),
        )
        .expect("merge");

    drop(store);
    let store = FsWalGrainStore::open(&dir.0).expect("reopen");
    assert!(store.list_branches(&key).expect("list").is_empty());
    assert_eq!(
        store.put_branch(&key, &branch),
        Err(StorageError::BranchSealed)
    );

    // Superseding the snapshot several times compacts the WAL.
    let bulky = vec![7_u8; 4096];
    let mut compacted = false;
    for seq in 2..10 {
        let before = store.wal_file_len(&key).expect("len");
        store
            .put_snapshot(&key, epoch, &snapshot(seq, &bulky), seq)
            .expect("snapshot");
        compacted |= store.wal_file_len(&key).expect("len") < before;
    }
    assert!(compacted, "the WAL never compacted");
    drop(store);
    let store = FsWalGrainStore::open(&dir.0).expect("reopen after compaction");
    assert_eq!(
        store
            .fence_bump_and_load(&key, 1)
            .expect("load")
            .snapshot
            .map(|s| s.last_turn_seq),
        Some(9)
    );
    assert_eq!(
        store.put_branch(&key, &branch),
        Err(StorageError::BranchSealed)
    );
}

#[test]
fn handoff_freeze_buffer_barrier_arbiter_quorum_and_stateless_pool() {
    let key = GrainKey::from_static("room", b"lobby");

    // 1. Freeze-before-snapshot capturing inbound mail triggers ReactivateLocal.
    let mut buf = ForwardingBuffer::new();
    buf.begin_freeze();
    assert!(buf.route_incoming("msg_during_snap_1").is_ok());
    assert!(buf.route_incoming("msg_during_snap_2").is_ok());
    assert_eq!(
        buf.finish_passivation_snapshot(key.clone(), GrainEpoch(1), 1_000, Duration::from_secs(2)),
        PassivationOutcome::ReactivateLocal {
            drained: vec!["msg_during_snap_1", "msg_during_snap_2"],
        }
    );

    // 1b. A passivation that hands its mail on returns the buffered mail and stays a stub,
    //     so later mail is never taken for local execution.
    buf.begin_freeze();
    assert!(buf.route_incoming("msg_during_handoff").is_ok());
    assert_eq!(
        buf.finish_passivation_handing_on(
            key.clone(),
            GrainEpoch(1),
            1_000,
            Duration::from_secs(2)
        ),
        (vec!["msg_during_handoff"], 3_000)
    );
    assert!(buf.stub_reply().is_some());
    assert!(buf.route_incoming("msg_after_handoff").is_ok());
    buf = ForwardingBuffer::new();

    // 2. Clean passivation enters PassivatedStub and expires after drain_window.
    buf.begin_freeze();
    assert_eq!(
        buf.finish_passivation_snapshot(key.clone(), GrainEpoch(2), 1_000, Duration::from_secs(2)),
        PassivationOutcome::Passivated {
            key: key.clone(),
            epoch: GrainEpoch(2),
            expires_at_ms: 3_000,
        }
    );
    assert_eq!(
        buf.stub_reply(),
        Some(ForwarderReply::GrainPassivated {
            key: key.clone(),
            epoch: GrainEpoch(2),
        })
    );
    assert!(!buf.is_expired_stub(2_999));
    assert!(buf.is_expired_stub(3_000));

    // 3. The live handoff flush barrier drains the buffered pre-handoff mail in
    //    FIFO order, then flips the target to flushed.
    let mut src = ForwardingBuffer::new();
    src.begin_freeze();
    src.route_incoming("pre_1").expect("buffer");
    src.route_incoming("pre_2").expect("buffer");
    let pre_batch =
        src.finish_live_handoff_snapshot(key.clone(), 2, RawWord::small(42), GrainEpoch(3));
    assert_eq!(
        src.stub_reply(),
        Some(ForwarderReply::GrainMoved {
            key: key.clone(),
            to_node_slot: 2,
            new_pid: RawWord::small(42),
            new_epoch: GrainEpoch(3),
        })
    );

    let mut target = HandoffTargetBuffer::new();
    for m in pre_batch {
        target.receive_pre_handoff(m);
    }
    assert!(!target.is_flushed());
    assert_eq!(target.mark_handoff_flushed(), vec!["pre_1", "pre_2"]);
    assert!(target.is_flushed());

    // 4. ArbiterShard + QuorumLease + ActivationSemaphore + StatelessWorkerPool.
    let dir = Arc::new(GrainDirectory::new());
    let quorum = Arc::new(QuorumLease::new(3, 3, 1_000));
    let sem = Arc::new(ActivationSemaphore::new(2));
    let arbiter = ArbiterShard::new(5, Arc::clone(&dir), Arc::clone(&quorum), Arc::clone(&sem));
    let store = InMemoryGrainStore::new();

    let opts = GrainOptions::single()
        .durability(DurabilityMode::None)
        .partition(PartitionPolicy::Consistency {
            lease_ttl: Duration::from_secs(5),
        });
    let act1 = arbiter
        .locate_or_activate(&key, opts, &store, 2_000, |_| (RawWord::small(1), 1, 1))
        .expect("quorum valid");
    assert_eq!(act1.residence.epoch.ring_view_epoch(), 5);
    assert_eq!(act1.residence.epoch.arbiter_seq(), 1);

    // Directory invalidate + Lease expiration -> LeaseExpired.
    dir.invalidate(&key);
    assert_eq!(
        arbiter
            .locate_or_activate(&key, opts, &store, 6_001, |_| (RawWord::small(2), 1, 1))
            .expect_err("lease expired"),
        GrainError::LeaseExpired
    );

    // Renew lease, then drop to minority (1 of 3) -> MinorityPartition.
    quorum.renew(3, 6_000);
    quorum.set_voters(3, 1);
    assert_eq!(
        arbiter
            .locate_or_activate(&key, opts, &store, 6_500, |_| (RawWord::small(2), 1, 1))
            .expect_err("minority partition"),
        GrainError::MinorityPartition
    );

    // ActivationSemaphore backpressure.
    let _p1 = sem.try_acquire().expect("slot 1");
    let _p2 = sem.try_acquire().expect("slot 2");
    assert_eq!(
        sem.try_acquire().unwrap_err(),
        GrainError::ActivationQueueFull
    );

    // StatelessWorkerPool round-robin without directory entries.
    let pool = StatelessWorkerPool::new(3);
    let picks: Vec<usize> = (0..6)
        .map(|_| pool.select_or_spawn(|_| true, Ok).expect("worker"))
        .collect();
    assert_eq!(picks, [1, 2, 3, 1, 2, 3]);
}

/// A worker is built with the pool unlocked and its place reserved: callers use the workers
/// already built, a failed build gives its place back, and dead workers are replaced.
#[test]
fn stateless_pool_builds_unlocked_and_replaces_dead_workers() {
    let pool = StatelessWorkerPool::new(2);
    assert_eq!(pool.select_or_spawn(|_| true, |_| Ok(10)), Ok(10));
    let second = pool.select_or_spawn(
        |_| true,
        |_| {
            // Re-entering the pool while a worker is built reaches the built one.
            let other = pool.select_or_spawn(|_| true, |_| panic!("the last place is reserved"));
            assert_eq!(other, Ok(10));
            Err(GrainError::MinorityPartition)
        },
    );
    assert_eq!(second, Err(GrainError::MinorityPartition));
    assert_eq!(pool.snapshot_workers(), [10]);
    assert_eq!(pool.select_or_spawn(|_| true, |_| Ok(20)), Ok(20));

    assert_eq!(pool.select_or_spawn(|w| *w != 10, |_| Ok(30)), Ok(30));
    assert_eq!(pool.snapshot_workers(), [20, 30]);
    assert_eq!(pool.close(), [20, 30]);
    assert_eq!(
        pool.select_or_spawn(|_| true, |_| Ok(40)),
        Err(GrainError::GrainNotFound)
    );
}

/// A type's limit counts only that type's wakes, and the node's limit counts them all.
#[test]
fn activation_permits_count_each_type_and_the_node() {
    let sem = Arc::new(ActivationSemaphore::new(2));
    let a = GrainKey::from_static("permit_a", b"").grain_type;
    let b = GrainKey::from_static("permit_b", b"").grain_type;
    let one = GrainOptions::single()
        .max_concurrent_activations(1)
        .activation;
    let held = sem.try_acquire_for(&a, one).expect("first wake of a");
    let refused = sem.try_acquire_for(&a, one);
    assert_eq!(refused.unwrap_err(), GrainError::ActivationQueueFull);
    let other = sem.try_acquire_for(&b, one).expect("another type");
    let c = GrainKey::from_static("permit_c", b"").grain_type;
    let refused = sem.try_acquire_for(&c, one);
    assert_eq!(refused.unwrap_err(), GrainError::ActivationQueueFull);
    assert_eq!((sem.in_flight(), sem.in_flight_for(&a)), (2, 1));
    drop(held);
    assert_eq!((sem.in_flight(), sem.in_flight_for(&a)), (1, 0));
    drop(
        sem.try_acquire_for(&a, one)
            .expect("the slot is free again"),
    );
    drop(other);
    assert_eq!(sem.in_flight(), 0);
}

#[test]
fn fs_wal_batched_journal_recovery_preserves_post_snapshot_turns() {
    let dir = TempDirGuard::new("batched_snap_recovery");
    let key = GrainKey::from_static("batched", b"b-1");

    {
        // Keep the snapshot and prune in the original WAL to exercise recovery
        // before compaction.
        let store = FsWalGrainStore::open_with_config(
            &dir.0,
            FsWalConfig {
                fsync_on_write: false,
            },
        )
        .expect("open");
        let loaded = store.fence_bump_and_load(&key, 0).expect("wake 1");
        assert_eq!(loaded.epoch, 1);

        // Single batched append_journal containing both Turn 1 and Turn 2.
        store
            .append_journal(
                &key,
                1,
                &[
                    JournalRecord::TurnStart {
                        turn_seq: 1,
                        schema: 1,
                        request_id: Some(RequestId(1)),
                        kind: JournalTurnKind::Call,
                        payload: b"t1".to_vec(),
                    },
                    JournalRecord::TurnCommit {
                        turn_seq: 1,
                        reply_bytes: b"r1".to_vec(),
                    },
                    JournalRecord::TurnStart {
                        turn_seq: 2,
                        schema: 1,
                        request_id: Some(RequestId(2)),
                        kind: JournalTurnKind::Call,
                        payload: b"t2".to_vec(),
                    },
                    JournalRecord::TurnCommit {
                        turn_seq: 2,
                        reply_bytes: b"r2".to_vec(),
                    },
                ],
            )
            .expect("append batch");

        // Bump to Epoch 2 and snapshot Turn 1 ONLY (pruning <= 1 while Turn 2 stays in journal).
        let loaded2 = store.fence_bump_and_load(&key, 0).expect("wake 2");
        assert_eq!(loaded2.epoch, 2);
        let snap1 = SnapshotRecord {
            epoch: 2,
            last_turn_seq: 1,
            schema: 1,
            payload_kind: SnapshotPayloadKind::OpaqueBytes,
            bytes: b"snap-at-1".to_vec(),
            dedup_entries: Vec::new(),
        };
        store.put_snapshot(&key, 2, &snap1, 1).expect("put snap 1");
    }

    // Reopen must keep snap-at-1 AND recover Turn 2 from the shared WAL batch without silent loss.
    let reopened = FsWalGrainStore::open(&dir.0).expect("reopen");
    let loaded3 = reopened.fence_bump_and_load(&key, 0).expect("wake 3");
    assert_eq!(loaded3.epoch, 3);
    assert_eq!(loaded3.snapshot.expect("snap").bytes, b"snap-at-1");
    assert_eq!(loaded3.journal.len(), 2);
    assert!(loaded3.journal.iter().all(|r| r.turn_seq() == 2));
}

#[test]
fn fs_wal_compaction_preserves_neighbor_grain_fence_epochs() {
    let dir = TempDirGuard::new("neighbor_fence");
    let key_a = GrainKey::from_static("neighbor", b"a-0");
    let target_shard = key_a.shard_index(FS_WAL_SHARDS);
    let mut n = 1u32;
    let key_b = loop {
        let candidate = GrainKey::from_static("neighbor", format!("b-{n}").as_bytes());
        if candidate.shard_index(FS_WAL_SHARDS) == target_shard {
            break candidate;
        }
        n += 1;
    };

    {
        let store = FsWalGrainStore::open_with_config(
            &dir.0,
            FsWalConfig {
                fsync_on_write: false,
            },
        )
        .expect("open");

        // Bump neighbor grain A repeatedly without snapshots (like DurabilityMode::None / unfenced).
        for expected in 1..=5 {
            let loaded = store.fence_bump_and_load(&key_a, 0).expect("bump a");
            assert_eq!(loaded.epoch, expected);
        }

        let neighbor_snapshot = build_snapshot_record(
            GrainEpoch(5),
            0,
            1,
            SnapshotPayloadKind::OpaqueBytes,
            vec![0; 4096],
            &RequestDedupRing::new(0),
        );
        store
            .put_snapshot(&key_a, 5, &neighbor_snapshot, 0)
            .expect("snapshot a");

        // A short journal prune should leave the live snapshot on disk in place.
        let loaded_b = store.fence_bump_and_load(&key_b, 0).expect("bump b");
        store
            .append_journal(
                &key_b,
                loaded_b.epoch,
                &[JournalRecord::TurnStart {
                    turn_seq: 1,
                    schema: 1,
                    request_id: None,
                    kind: JournalTurnKind::Cast,
                    payload: b"b1".to_vec(),
                }],
            )
            .expect("append b");
        let mut snap_b = SnapshotRecord {
            epoch: loaded_b.epoch,
            last_turn_seq: 1,
            schema: 1,
            payload_kind: SnapshotPayloadKind::OpaqueBytes,
            bytes: b"b-snap".to_vec(),
            dedup_entries: Vec::new(),
        };
        let before = store.wal_file_len(&key_b).expect("WAL length");
        store
            .put_snapshot(&key_b, loaded_b.epoch, &snap_b, 1)
            .expect("snapshot b");
        let first_len = store.wal_file_len(&key_b).expect("WAL length");
        assert!(first_len > before, "small prune rewrote the shard");

        // Repeated journal prunes must eventually pay for a rewrite.
        for turn_seq in 2..=24 {
            store
                .append_journal(
                    &key_b,
                    loaded_b.epoch,
                    &[JournalRecord::TurnStart {
                        turn_seq,
                        schema: 1,
                        request_id: None,
                        kind: JournalTurnKind::Cast,
                        payload: vec![2; 2048],
                    }],
                )
                .expect("append b");
            snap_b.last_turn_seq = turn_seq;
            store
                .put_snapshot(&key_b, loaded_b.epoch, &snap_b, turn_seq)
                .expect("snapshot b");
            assert!(store.wal_file_len(&key_b).expect("WAL length") <= 2 * first_len);
        }
    }

    // Reopen must preserve grain A's max_epoch = 5 across shard WAL compaction.
    let reopened = FsWalGrainStore::open(&dir.0).expect("reopen");
    assert_eq!(
        reopened.append_journal(
            &key_a,
            5,
            &[JournalRecord::TurnStart {
                turn_seq: 1,
                schema: 1,
                request_id: None,
                kind: JournalTurnKind::Call,
                payload: b"post-reopen".to_vec(),
            }],
        ),
        Ok(())
    );
    let loaded_a = reopened
        .fence_bump_and_load(&key_a, 0)
        .expect("bump a after reopen");
    assert_eq!(loaded_a.epoch, 6);
    assert_eq!(
        loaded_a.snapshot.expect("neighbor snapshot").bytes,
        vec![0; 4096]
    );
    let loaded_b = reopened.fence_bump_and_load(&key_b, 0).expect("load b");
    assert_eq!(loaded_b.snapshot.expect("snapshot b").last_turn_seq, 24);
    assert!(loaded_b.journal.is_empty());
}

#[test]
fn fs_wal_rejects_mid_file_corruption() {
    // 1. Mid-file WAL CRC flip followed by another frame must error with CorruptData.
    {
        let dir = TempDirGuard::new("mid_wal_crc");
        let key = GrainKey::from_static("corrupt", b"mid-crc");
        let wal_path = {
            let store = FsWalGrainStore::open(&dir.0).expect("open");
            store.fence_bump_and_load(&key, 0).expect("bump 1");
            store.fence_bump_and_load(&key, 0).expect("bump 2");
            store.wal_path_for_key(&key)
        };
        let mut bytes = fs::read(&wal_path).expect("read wal");
        assert!(bytes.len() > 20);
        // Flip a byte inside the first frame's payload (after 12B header) while frame 2 follows!
        bytes[14] ^= 0xff;
        fs::write(&wal_path, &bytes).expect("write corrupted wal");

        let err = FsWalGrainStore::open(&dir.0).expect_err("mid-file WAL CRC must fail");
        assert!(matches!(err, StorageError::CorruptData(_)));
    }

    // 2. Non-zero bad WAL magic must error with CorruptData instead of silently truncating.
    {
        let dir = TempDirGuard::new("bad_wal_magic");
        let key = GrainKey::from_static("corrupt", b"bad-magic");
        let wal_path = {
            let store = FsWalGrainStore::open(&dir.0).expect("open");
            store.fence_bump_and_load(&key, 0).expect("bump");
            store.wal_path_for_key(&key)
        };
        let mut f = OpenOptions::new()
            .append(true)
            .open(&wal_path)
            .expect("open wal");
        f.write_all(b"NOPE_GARBAGE_BYTES")
            .expect("append bad magic");

        let err = FsWalGrainStore::open(&dir.0).expect_err("bad WAL magic must fail");
        assert!(matches!(err, StorageError::CorruptData(_)));
    }
}

#[test]
fn replay_rejects_non_sequential_effect_idx() {
    let store = InMemoryGrainStore::new();
    let key = GrainKey::from_static("seq", b"s-1");
    let loaded = store.fence_bump_and_load(&key, 0).expect("wake 1");
    store
        .append_journal(
            &key,
            loaded.epoch,
            &[
                JournalRecord::TurnStart {
                    turn_seq: 1,
                    schema: 1,
                    request_id: None,
                    kind: JournalTurnKind::Call,
                    payload: b"go".to_vec(),
                },
                // Gap: effect_idx 1 recorded without effect_idx 0.
                JournalRecord::EffectCompletion {
                    turn_seq: 1,
                    effect_idx: 1,
                    result_bytes: b"out-of-order".to_vec(),
                },
            ],
        )
        .expect("append gapped effect");

    let loaded2 = store.fence_bump_and_load(&key, 0).expect("wake 2");
    let err = JournalReplayCursor::from_loaded(&loaded2, 16)
        .expect_err("mismatched effect_idx must fail replay admission");
    assert!(matches!(
        err,
        GrainError::Storage(StorageError::CorruptData(_))
    ));
}

#[test]
fn concurrent_activation_publishes_only_the_winning_epoch() {
    let key = GrainKey::from_static("activation", b"shared");
    let arbiter = ArbiterShard::new(
        1,
        Arc::new(GrainDirectory::new()),
        Arc::new(QuorumLease::single_node(0)),
        Arc::new(ActivationSemaphore::new(2)),
    );
    let store = InMemoryGrainStore::new();
    let opts = GrainOptions::single().durability(DurabilityMode::Journal);
    let (start, started) = std::sync::mpsc::channel();
    let (finish, finished) = std::sync::mpsc::channel();
    let (first, second) = std::thread::scope(|scope| {
        let (arbiter_ref, key_ref, store_ref) = (&arbiter, &key, &store);
        let second = scope.spawn(move || {
            started
                .recv_timeout(Duration::from_secs(1))
                .expect("first activation reached allocation");
            let result = arbiter_ref
                .locate_or_activate(key_ref, opts, store_ref, 0, |_| (RawWord::pid(2, 0), 0, 1))
                .expect("second activation");
            finish.send(()).expect("first activation waiting");
            result
        });
        let first = arbiter
            .locate_or_activate(&key, opts, &store, 0, |_| {
                start.send(()).expect("start concurrent activation");
                let _ = finished.recv_timeout(Duration::from_millis(100));
                (RawWord::pid(1, 0), 0, 1)
            })
            .expect("first activation");
        (first, second.join().expect("second activation completed"))
    });
    assert_eq!(
        first.loaded.as_ref().map(|record| GrainEpoch(record.epoch)),
        Some(first.residence.epoch),
        "a newly published residence must own the loaded record"
    );
    assert!(!first.was_existing);
    assert!(second.was_existing);
    assert!(second.loaded.is_none());
    assert_eq!(first.residence, second.residence);
    assert_eq!(store.current_epoch(&key), first.residence.epoch.as_u64());
}

#[test]
fn committed_replay_rejects_extra_and_missing_effects() {
    let store = InMemoryGrainStore::new();
    let key = GrainKey::from_static("replay", b"committed");
    let record = store.fence_bump_and_load(&key, 0).expect("initial fence");
    store
        .append_journal(
            &key,
            record.epoch,
            &[
                JournalRecord::TurnStart {
                    turn_seq: 1,
                    schema: 1,
                    request_id: None,
                    kind: JournalTurnKind::Call,
                    payload: Vec::new(),
                },
                JournalRecord::EffectCompletion {
                    turn_seq: 1,
                    effect_idx: 0,
                    result_bytes: b"effect".to_vec(),
                },
                JournalRecord::TurnCommit {
                    turn_seq: 1,
                    reply_bytes: b"reply".to_vec(),
                },
            ],
        )
        .expect("write committed turn");
    let loaded = store.fence_bump_and_load(&key, 0).expect("reload");
    let epoch = GrainEpoch(loaded.epoch);
    let (mut cursor, _) = JournalReplayCursor::from_loaded(&loaded, 0).expect("restore");
    cursor
        .begin_next_replay_turn()
        .unwrap()
        .expect("committed turn");
    let finish = |cursor: &mut JournalReplayCursor, reply: &[u8]| {
        cursor.finish_turn(&key, epoch, DurabilityMode::Journal, &store, reply)
    };

    let mut unused_effect = cursor.clone();
    let missing = finish(&mut unused_effect, b"reply");

    let result = cursor
        .run_or_replay_effect(&key, epoch, DurabilityMode::Journal, &store, || {
            panic!("recorded effect ran live")
        })
        .expect("consume recorded effect");
    assert_eq!(result, b"effect");
    let ran = AtomicUsize::new(0);
    let extra =
        cursor
            .clone()
            .run_or_replay_effect(&key, epoch, DurabilityMode::Journal, &store, || {
                ran.fetch_add(1, Ordering::Relaxed);
                Ok(Vec::new())
            });
    assert_eq!(ran.load(Ordering::Relaxed), 0, "extra effect ran live");
    for result in [missing, extra.map(|_| 0)] {
        assert!(matches!(
            result,
            Err(GrainError::Storage(StorageError::CorruptData(_)))
        ));
    }
    assert_eq!(finish(&mut cursor, b"reply"), Ok(1));
}

#[test]
fn fs_wal_refuses_second_open_until_owner_drops() {
    let dir = TempDirGuard::new("exclusive_open");
    let first = FsWalGrainStore::open(&dir.0).expect("initial open");
    assert!(matches!(
        FsWalGrainStore::open(dir.0.join(".")),
        Err(StorageError::Io(_))
    ));
    drop(first);
    FsWalGrainStore::open(&dir.0).expect("reopen after owner drops");
}

#[test]
fn fs_wal_failed_snapshot_append_does_not_publish_snapshot() {
    let dir = TempDirGuard::new("snapshot_append_failure");
    let key = GrainKey::from_static("snapshot", b"failed-append");
    let store = FsWalGrainStore::open(&dir.0).expect("open");
    let loaded = store.fence_bump_and_load(&key, 0).expect("fence");
    let wal = store.wal_path_for_key(&key);
    let backup = wal.with_extension("backup");
    fs::rename(&wal, &backup).expect("move WAL aside");
    fs::create_dir(&wal).expect("prevent WAL append");

    let snap = build_snapshot_record(
        GrainEpoch(loaded.epoch),
        0,
        1,
        SnapshotPayloadKind::OpaqueBytes,
        b"uncommitted".to_vec(),
        &RequestDedupRing::new(0),
    );
    assert!(store.put_snapshot(&key, loaded.epoch, &snap, 0).is_err());
    fs::remove_dir(&wal).expect("unblock WAL");
    fs::rename(backup, wal).expect("restore WAL");
    drop(store);
    let recovered = FsWalGrainStore::open(&dir.0).expect("reopen");
    let loaded = recovered.fence_bump_and_load(&key, 0).expect("load");
    assert!(loaded.snapshot.is_none(), "failed snapshot survived reopen");
}

#[test]
fn fs_wal_compaction_failure_preserves_successful_snapshot_commit() {
    let dir = TempDirGuard::new("snapshot_compaction_failure");
    let key = GrainKey::from_static("snapshot", b"failed-compaction");
    let store = FsWalGrainStore::open(&dir.0).expect("open");
    let loaded = store.fence_bump_and_load(&key, 0).expect("fence");
    store
        .append_journal(
            &key,
            loaded.epoch,
            &[JournalRecord::TurnCommit {
                turn_seq: 1,
                reply_bytes: vec![7; 4096],
            }],
        )
        .expect("append journal");
    let wal = store.wal_path_for_key(&key);
    let temp = wal.with_extension("log.tmp");
    fs::create_dir(&temp).expect("prevent compaction");
    let mut snap = build_snapshot_record(
        GrainEpoch(loaded.epoch),
        1,
        1,
        SnapshotPayloadKind::OpaqueBytes,
        b"committed".to_vec(),
        &RequestDedupRing::new(0),
    );
    store
        .put_snapshot(&key, loaded.epoch, &snap, 1)
        .expect("snapshot commit");
    drop(store);
    fs::remove_dir(&temp).expect("unblock compaction");
    // Simulate a crash while writing the replacement, before the rename.
    fs::write(&temp, b"GWAL\x02").expect("leave partial compaction file");
    let reopened = FsWalGrainStore::open(&dir.0).expect("recover without compaction");
    let loaded = reopened.fence_bump_and_load(&key, 0).expect("load");
    assert_eq!(loaded.snapshot.as_ref(), Some(&snap));
    assert!(
        loaded.journal.is_empty(),
        "explicit prune frontier must survive"
    );
    let before = reopened.wal_file_len(&key).expect("WAL length");
    snap.epoch = loaded.epoch;
    reopened
        .put_snapshot(&key, loaded.epoch, &snap, 1)
        .expect("retry compaction");
    assert!(
        !temp.exists(),
        "successful compaction must replace the temp file"
    );
    assert!(reopened.wal_file_len(&key).expect("WAL length") < before);
}

/// A frame written in another format version is refused, not read with this layout.
#[test]
fn fs_wal_rejects_another_format_version() {
    let dir = TempDirGuard::new("format_version");
    let key = GrainKey::from_static("versions", b"id");
    let store = FsWalGrainStore::open(&dir.0).expect("open");
    store.fence_bump_and_load(&key, 0).expect("write a frame");
    let wal = store.wal_path_for_key(&key);
    drop(store);
    let mut bytes = fs::read(&wal).expect("read WAL");
    assert_eq!(&bytes[..8], b"GWAL\x05\x00\x00\x00");
    bytes[4] = 2;
    fs::write(&wal, bytes).expect("rewrite WAL");
    let err = FsWalGrainStore::open(&dir.0).expect_err("older format version");
    assert!(
        matches!(&err, StorageError::CorruptData(msg) if msg.contains("format version 2")),
        "{err:?}"
    );
}

#[test]
fn fs_wal_rejects_journal_count_beyond_frame_before_reserving() {
    let dir = TempDirGuard::new("journal_count_bound");
    let key = GrainKey::from_static("bounds", b"id");
    let wal = {
        let store = FsWalGrainStore::open(&dir.0).expect("open");
        store.wal_path_for_key(&key)
    };
    let mut payload = vec![2]; // JournalAppend
    payload.extend_from_slice(&6_u32.to_le_bytes());
    payload.extend_from_slice(b"bounds");
    payload.extend_from_slice(&2_u32.to_le_bytes());
    payload.extend_from_slice(b"id");
    payload.extend_from_slice(&1_u64.to_le_bytes());
    payload.extend_from_slice(&4096_u32.to_le_bytes()); // No records follow.
    let mut frame = b"GWAL".to_vec();
    frame.extend_from_slice(&3_u32.to_le_bytes()); // Format version.
    frame.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    frame.extend_from_slice(&crc32fast::hash(&payload).to_le_bytes());
    frame.extend_from_slice(&payload);
    fs::write(wal, frame).expect("write CRC-valid frame");
    assert_eq!(
        FsWalGrainStore::open(&dir.0).expect_err("invalid count"),
        StorageError::CorruptData("journal record count exceeds remaining frame bytes".into())
    );
}

#[test]
fn fs_wal_compacts_repeated_snapshots_without_journal_records() {
    let dir = TempDirGuard::new("repeated_snapshots");
    let key = GrainKey::from_static("snapshot", b"repeated");
    let config = FsWalConfig {
        fsync_on_write: false,
    };
    let mut store = FsWalGrainStore::open_with_config(&dir.0, config.clone()).expect("open store");
    let epoch = store.fence_bump_and_load(&key, 0).expect("fence").epoch;
    let mut snapshot = build_snapshot_record(
        GrainEpoch(epoch),
        0,
        1,
        SnapshotPayloadKind::OpaqueBytes,
        vec![0; 4096],
        &RequestDedupRing::new(0),
    );
    store
        .put_snapshot(&key, epoch, &snapshot, 0)
        .expect("first snapshot");
    let first_len = store.wal_file_len(&key).expect("WAL length");
    for version in 1..=32 {
        snapshot.bytes[0] = version;
        store
            .put_snapshot(&key, epoch, &snapshot, 0)
            .expect("replace snapshot");
        assert!(store.wal_file_len(&key).expect("WAL length") <= first_len * 2);
        if version == 1 {
            drop(store);
            store = FsWalGrainStore::open_with_config(&dir.0, config.clone()).expect("reopen WAL");
        }
    }
    drop(store);
    let reopened = FsWalGrainStore::open(&dir.0).expect("reopen compacted store");
    let loaded = reopened.fence_bump_and_load(&key, epoch + 1).expect("load");
    assert_eq!(loaded.snapshot, Some(snapshot));
    assert!(loaded.journal.is_empty());
}

#[test]
fn arbiter_refuses_saturation_and_releases_permits() {
    let semaphore = Arc::new(ActivationSemaphore::new(2));
    let arbiter = ArbiterShard::new(
        1,
        Arc::new(GrainDirectory::new()),
        Arc::new(QuorumLease::single_node(0)),
        Arc::clone(&semaphore),
    );
    let store = InMemoryGrainStore::new();
    let options = GrainOptions::single().max_concurrent_activations(1);
    let key = GrainKey::from_static("limits", b"busy");
    let held = semaphore
        .try_acquire_for(&key.grain_type, options.activation)
        .expect("first slot");
    let refusal =
        arbiter.locate_or_activate(&key, options, &store, 0, |_| (RawWord::pid(1, 0), 0, 1));
    assert!(matches!(refusal, Err(GrainError::ActivationQueueFull)));

    let second = semaphore.try_acquire().expect("node still has capacity");
    let refusal = arbiter.locate_or_activate(&key, GrainOptions::single(), &store, 0, |_| {
        (RawWord::pid(1, 0), 0, 1)
    });
    assert!(matches!(refusal, Err(GrainError::ActivationQueueFull)));
    drop((held, second));
    assert!(
        arbiter
            .locate_or_activate(&key, options, &store, 0, |_| { (RawWord::pid(1, 0), 0, 1) })
            .is_ok()
    );
}

#[test]
fn storage_refuses_fence_exhaustion_and_unowned_writes() {
    let dir = TempDirGuard::new("fence_exhaustion");
    let wal = FsWalGrainStore::open(&dir.0).expect("open WAL");
    let mem = InMemoryGrainStore::new();
    let key = GrainKey::from_static("fence", b"a");
    let unknown = GrainKey::from_static("fence", b"b");
    for store in [&mem as &dyn GrainStorageAdapter, &wal] {
        let snap = build_snapshot_record(
            GrainEpoch(1),
            0,
            1,
            SnapshotPayloadKind::OpaqueBytes,
            Vec::new(),
            &RequestDedupRing::new(0),
        );
        assert!(matches!(
            store.put_snapshot(&unknown, 1, &snap, 0),
            Err(StorageError::StaleEpoch(_))
        ));
        assert!(matches!(
            store.append_journal(&unknown, 1, &[]),
            Err(StorageError::StaleEpoch(_))
        ));
        assert!(
            store
                .list_keys_by_type(&key.grain_type, 0, 10)
                .unwrap()
                .keys
                .is_empty()
        );

        assert_eq!(
            store.fence_bump_and_load(&key, u64::MAX).unwrap().epoch,
            u64::MAX
        );
        assert!(
            matches!(
                store.fence_bump_and_load(&key, 0),
                Err(StorageError::CorruptData(_))
            ),
            "must report fence exhaustion as invalid storage state"
        );
    }
    let len = wal.wal_file_len(&key).unwrap();
    drop(wal);
    let wal = FsWalGrainStore::open(&dir.0).unwrap();
    assert!(matches!(
        wal.fence_bump_and_load(&key, 0),
        Err(StorageError::CorruptData(_))
    ));
    assert_eq!(wal.wal_file_len(&key).unwrap(), len);
}

#[test]
fn storage_rejects_inconsistent_snapshot_and_reserved_effect_position() {
    let dir = TempDirGuard::new("record_validation");
    let wal = FsWalGrainStore::open(&dir.0).unwrap();
    let mem = InMemoryGrainStore::new();
    let key = GrainKey::from_static("validation", b"a");
    let mut snap = build_snapshot_record(
        GrainEpoch(1),
        1,
        1,
        SnapshotPayloadKind::OpaqueBytes,
        Vec::new(),
        &RequestDedupRing::new(0),
    );
    for store in [&mem as &dyn GrainStorageAdapter, &wal] {
        store.fence_bump_and_load(&key, 0).unwrap();
        snap.epoch = 2;
        snap.last_turn_seq = 1;
        assert!(store.put_snapshot(&key, 1, &snap, 1).is_err());
        snap.epoch = 1;
        store.put_snapshot(&key, 1, &snap, 1).unwrap();
        snap.last_turn_seq = 0;
        assert!(store.put_snapshot(&key, 1, &snap, 0).is_err());
        let start = JournalRecord::TurnStart {
            turn_seq: 2,
            schema: 1,
            request_id: None,
            kind: JournalTurnKind::Cast,
            payload: Vec::new(),
        };
        store.append_journal(&key, 1, &[start]).unwrap();
        let effect = JournalRecord::EffectCompletion {
            turn_seq: 2,
            effect_idx: u32::MAX - 1,
            result_bytes: Vec::new(),
        };
        assert!(store.append_journal(&key, 1, &[effect]).is_err());
        let commit = JournalRecord::TurnCommit {
            turn_seq: 2,
            reply_bytes: Vec::new(),
        };
        store.append_journal(&key, 1, &[commit]).unwrap();
    }
    drop(wal);
    FsWalGrainStore::open(&dir.0).expect("reopen validated history");
}

#[test]
fn dropped_fence_refuses_and_dropped_ack_reports_record_presence() {
    let store = InMemoryGrainStore::new();
    let key = GrainKey::from_static("fault", b"a");
    let id = ReminderId(1);
    store.faults().inject(
        Some(FaultOp::FenceBumpAndLoad),
        Some(key.clone()),
        1,
        FaultAction::DropWrite,
    );
    assert!(matches!(
        store.fence_bump_and_load(&key, 0),
        Err(StorageError::InjectedFault(_))
    ));
    assert_eq!(store.current_epoch(&key), 0);
    store.fence_bump_and_load(&key, 0).unwrap();
    store.faults().inject(
        Some(FaultOp::AckReminder),
        Some(key.clone()),
        2,
        FaultAction::DropWrite,
    );
    assert!(matches!(
        store.ack_or_advance_reminder(&key, 2, id, 0, None),
        Err(StorageError::StaleEpoch(_))
    ));
    assert_eq!(
        store.ack_or_advance_reminder(&key, 1, id, 0, None),
        Ok(false)
    );
}

#[test]
fn reminder_ack_requires_dispatch_and_does_not_rearm_missing_storage() {
    let store = InMemoryGrainStore::new();
    let key = GrainKey::from_static("reminder", b"a");
    let other = GrainKey::from_static("reminder", b"b");
    let id = ReminderId(1);
    let epoch = GrainEpoch(store.fence_bump_and_load(&key, 0).unwrap().epoch);
    store.fence_bump_and_load(&other, 0).unwrap();
    let mut scheduler = ReminderScheduler::new();
    let mut record = ReminderRecord {
        reminder_id: id,
        name: "repeat".into(),
        payload: Vec::new(),
        schedule: ReminderSchedule::OneShot { due_epoch_ms: 10 },
    };
    scheduler
        .register_and_persist(&store, key.clone(), epoch, record.clone())
        .unwrap();
    assert!(
        store
            .ack_or_advance_reminder(&key, epoch.0, id, 10, Some(20))
            .is_err()
    );
    let undispatched = ReminderLeaseToken::default();
    assert_eq!(
        scheduler.ack_delivery(&store, &key, epoch, id, undispatched),
        Err(GrainError::ReminderNotFound(id))
    );
    assert!(!scheduler.cancel(&store, &other, epoch, id).unwrap());
    assert_eq!(scheduler.peek_next_due_ms(), Some(10));

    record.schedule = ReminderSchedule::Repeating {
        next_due_epoch_ms: 20,
        interval_ms: 10,
    };
    scheduler
        .register_and_persist(&store, key.clone(), epoch, record)
        .unwrap();
    assert_eq!(scheduler.peek_next_due_ms(), Some(20));
    let (due, _) = scheduler.poll_due(20);
    assert_eq!(due.len(), 1);
    assert!(
        store
            .ack_or_advance_reminder(&key, epoch.0, id, 20, None)
            .unwrap()
    );
    assert_eq!(
        scheduler.ack_delivery(&store, &key, epoch, id, due[0].lease),
        Err(GrainError::ReminderNotFound(id))
    );
    assert_eq!(scheduler.active_count(), 0);
    assert_eq!(scheduler.peek_next_due_ms(), None);
}

#[test]
fn fs_wal_truncates_a_complete_final_frame_with_bad_checksum() {
    let dir = TempDirGuard::new("final_crc");
    let key = GrainKey::from_static("corrupt", b"last");
    let (wal_path, intact) = {
        let store = FsWalGrainStore::open(&dir.0).unwrap();
        store.fence_bump_and_load(&key, 0).unwrap();
        let path = store.wal_path_for_key(&key);
        let intact = fs::read(&path).unwrap();
        store.fence_bump_and_load(&key, 0).unwrap();
        (path, intact)
    };
    let mut bytes = fs::read(&wal_path).unwrap();
    *bytes.last_mut().unwrap() ^= 1;
    fs::write(&wal_path, &bytes).unwrap();
    let store = FsWalGrainStore::open(&dir.0).expect("recover through the intact frame");
    assert_eq!(fs::read(wal_path).unwrap(), intact);
    assert_eq!(store.fence_bump_and_load(&key, 0).unwrap().epoch, 2);
}

#[test]
fn replay_preserves_upcast_progress_and_effect_position_on_errors() {
    let store = InMemoryGrainStore::new();
    let key = GrainKey::from_static("retry", b"a");
    let epoch = GrainEpoch(store.fence_bump_and_load(&key, 0).unwrap().epoch);
    let start = JournalRecord::TurnStart {
        turn_seq: 1,
        schema: 1,
        request_id: None,
        kind: JournalTurnKind::Cast,
        payload: vec![1],
    };
    store.append_journal(&key, epoch.0, &[start]).unwrap();
    let loaded = store.fence_bump_and_load(&key, 0).unwrap();
    let epoch = GrainEpoch(loaded.epoch);
    let (mut cursor, _) = JournalReplayCursor::from_loaded(&loaded, 0).unwrap();
    assert!(
        cursor
            .upcast_pending_entries(3, |schema, bytes| {
                assert_eq!(bytes, &[schema as u8]);
                if schema == 2 {
                    return Err(GrainError::InvalidKey("upcast".into()));
                }
                Ok(vec![2])
            })
            .is_err()
    );
    cursor
        .upcast_pending_entries(3, |schema, bytes| {
            assert_eq!(bytes, &[schema as u8]);
            Ok(vec![schema as u8 + 1])
        })
        .unwrap();
    assert_eq!(
        cursor.begin_next_replay_turn().unwrap().unwrap().payload,
        vec![3]
    );

    // The first append is the fence check, so nothing ran and nothing was written.
    store.faults().inject(
        Some(FaultOp::AppendJournal),
        Some(key.clone()),
        1,
        FaultAction::FailIo("fence check".into()),
    );
    assert!(
        cursor
            .run_or_replay_effect(&key, epoch, DurabilityMode::Journal, &store, || {
                panic!("ran without its fence check")
            })
            .is_err()
    );
    let failed = GrainError::InvalidKey("callback".into());
    assert_eq!(
        cursor.run_or_replay_effect(&key, epoch, DurabilityMode::Journal, &store, || {
            Err(failed.clone())
        }),
        Err(failed.clone())
    );
    assert!(
        !cursor.is_replaying(),
        "a failed effect cannot supply a replay reply"
    );
    assert_eq!(
        cursor
            .run_or_replay_effect(&key, epoch, DurabilityMode::Journal, &store, || Ok(vec![8]))
            .unwrap(),
        vec![8]
    );

    store.faults().inject(
        Some(FaultOp::AppendJournal),
        Some(key.clone()),
        1,
        FaultAction::FailIo("commit".into()),
    );
    assert!(
        cursor
            .finish_turn(&key, epoch, DurabilityMode::Journal, &store, &[])
            .is_err()
    );
    assert_eq!(
        cursor.finish_turn(&key, epoch, DurabilityMode::Journal, &store, &[]),
        Ok(1)
    );
    let loaded = store.fence_bump_and_load(&key, 0).unwrap();
    assert!(matches!(
        &loaded.journal[1],
        JournalRecord::EffectCompletion { effect_idx: 0, result_bytes, .. }
            if result_bytes == &[8]
    ));
}

#[test]
fn completion_without_a_primary_cannot_replace_a_dedup_reply() {
    let mut ring = RequestDedupRing::new(1);
    let mut inflight = InFlightDedup::new();
    let id = RequestId(1);
    assert_eq!(
        inflight.admit_or_coalesce_with(&mut ring, id, (), |()| false, &mut Vec::new()),
        Ok(DedupAdmission::ExecutePrimary)
    );
    assert_eq!(
        inflight.complete(&mut ring, id, &Ok(Arc::from(&b"first"[..]))),
        vec![()]
    );
    assert!(
        inflight
            .complete(&mut ring, id, &Ok(Arc::from(&b"late"[..])))
            .is_empty()
    );
    assert_eq!(ring.peek(DedupKey::Call(id)).unwrap().as_ref(), b"first");
}

#[cfg(target_os = "linux")]
#[test]
fn failed_wal_rollback_refuses_writes_until_reopen() {
    let dir = TempDirGuard::new("uncertain_append");
    let key = GrainKey::from_static("wal", b"rollback");
    let store = FsWalGrainStore::open(&dir.0).unwrap();
    assert_eq!(store.fence_bump_and_load(&key, 0).unwrap().epoch, 1);
    let wal = store.wal_path_for_key(&key);
    let saved = wal.with_extension("saved");
    fs::rename(&wal, &saved).unwrap();
    std::os::unix::fs::symlink("/dev/full", &wal).unwrap();
    assert!(
        store
            .fence_bump_and_load(&key, 0)
            .unwrap_err()
            .to_string()
            .contains("WAL rollback failed")
    );
    fs::rename(saved, wal).unwrap();
    assert!(
        store
            .fence_bump_and_load(&key, 0)
            .unwrap_err()
            .to_string()
            .contains("reopen grain store")
    );
    drop(store);
    let store = FsWalGrainStore::open(&dir.0).unwrap();
    assert_eq!(store.fence_bump_and_load(&key, 0).unwrap().epoch, 2);
}

#[test]
fn fs_wal_rejects_a_frame_in_the_wrong_shard() {
    let dir = TempDirGuard::new("wrong_shard");
    let key = GrainKey::from_static("wal", b"placement");
    let wal = {
        let store = FsWalGrainStore::open(&dir.0).unwrap();
        store.fence_bump_and_load(&key, 0).unwrap();
        store.wal_path_for_key(&key)
    };
    let wrong = (key.shard_index(64) + 1) % 64;
    fs::rename(wal, dir.0.join(format!("shard_{wrong:02}")).join("wal.log")).unwrap();
    assert!(matches!(
        FsWalGrainStore::open(&dir.0),
        Err(StorageError::CorruptData(_))
    ));
}

/// An aborted turn survives a WAL reopen, is not replayed, and leaves only its reply in the
/// request dedup ring; a turn after it replays as usual.
/// A recovered reminder turn and a call that share one request ID keep separate
/// deduplication entries, through replay and through a stored snapshot.
#[test]
fn reminder_and_call_dedup_entries_do_not_alias() {
    let dir = TempDirGuard::new("dedup_kinds");
    let wal = FsWalGrainStore::open(&dir.0).unwrap();
    let mem = InMemoryGrainStore::new();
    let key = GrainKey::from_static("dedup_kinds", b"k");
    let shared = RequestId(42);
    let journal = [
        JournalRecord::TurnStart {
            turn_seq: 1,
            schema: 1,
            request_id: Some(shared),
            kind: JournalTurnKind::Reminder,
            payload: Vec::new(),
        },
        JournalRecord::TurnCommit {
            turn_seq: 1,
            reply_bytes: Vec::new(),
        },
    ];
    for store in [&mem as &dyn GrainStorageAdapter, &wal] {
        store.fence_bump_and_load(&key, 0).unwrap();
        store.append_journal(&key, 1, &journal).unwrap();
        let loaded = store.fence_bump_and_load(&key, 1).unwrap();
        let (cursor, mut dedup) = JournalReplayCursor::from_loaded(&loaded, 4).unwrap();
        assert!(dedup.lookup(DedupKey::Call(shared)).is_none());
        assert!(dedup.lookup(DedupKey::Reminder(shared)).is_some());

        dedup.record(DedupKey::Call(shared), Arc::from(&b"call"[..]));
        let snap = build_snapshot_record(
            GrainEpoch(2),
            cursor.last_turn_seq(),
            1,
            SnapshotPayloadKind::PortableEtf,
            Vec::new(),
            &dedup,
        );
        store.put_snapshot(&key, 2, &snap, 1).unwrap();
    }
    drop(wal);
    let wal = FsWalGrainStore::open(&dir.0).unwrap();
    for store in [&mem as &dyn GrainStorageAdapter, &wal] {
        let loaded = store.fence_bump_and_load(&key, 2).unwrap();
        let (_, mut dedup) = JournalReplayCursor::from_loaded(&loaded, 4).unwrap();
        assert_eq!(
            dedup.lookup(DedupKey::Call(shared)).as_deref(),
            Some(&b"call"[..])
        );
        assert_eq!(
            dedup.lookup(DedupKey::Reminder(shared)).as_deref(),
            Some(&b""[..])
        );
    }
}

#[test]
fn aborted_turn_is_skipped_on_replay_and_keeps_its_reply() {
    let dir = TempDirGuard::new("turn_abort");
    let wal = FsWalGrainStore::open(&dir.0).unwrap();
    let mem = InMemoryGrainStore::new();
    let key = GrainKey::from_static("abort", b"a");
    let start = |turn_seq, request_id| JournalRecord::TurnStart {
        turn_seq,
        schema: 1,
        request_id,
        kind: JournalTurnKind::Call,
        payload: vec![turn_seq as u8],
    };
    let journal = [
        start(1, Some(RequestId(7))),
        JournalRecord::EffectCompletion {
            turn_seq: 1,
            effect_idx: 0,
            result_bytes: vec![9],
        },
        JournalRecord::TurnAbort {
            turn_seq: 1,
            reply_bytes: Some(b"refused".to_vec()),
        },
        start(2, Some(RequestId(8))),
        JournalRecord::TurnAbort {
            turn_seq: 2,
            reply_bytes: None,
        },
        start(3, None),
    ];
    for store in [&mem as &dyn GrainStorageAdapter, &wal] {
        store.fence_bump_and_load(&key, 0).unwrap();
        store.append_journal(&key, 1, &journal).unwrap();
    }
    drop(wal);
    let wal = FsWalGrainStore::open(&dir.0).unwrap();
    for store in [&mem as &dyn GrainStorageAdapter, &wal] {
        let loaded = store.fence_bump_and_load(&key, 1).unwrap();
        assert_eq!(loaded.journal, journal);
        let (mut cursor, mut dedup) = JournalReplayCursor::from_loaded(&loaded, 4).unwrap();
        assert_eq!(
            dedup.lookup(DedupKey::Call(RequestId(7))).as_deref(),
            Some(&b"refused"[..])
        );
        assert!(dedup.lookup(DedupKey::Call(RequestId(8))).is_none());
        assert_eq!(cursor.last_turn_seq(), 3);
        let resumed = cursor.begin_next_replay_turn().unwrap().expect("tail turn");
        assert_eq!((resumed.turn_seq, resumed.committed_reply), (3, None));
        assert_eq!(cursor.begin_next_replay_turn(), Ok(None));
    }

    let abort = JournalRecord::TurnAbort {
        turn_seq: 2,
        reply_bytes: None,
    };
    let commit = JournalRecord::TurnCommit {
        turn_seq: 2,
        reply_bytes: Vec::new(),
    };
    let mut loaded = dreamvm_core_actor::grain::LoadedGrainRecord {
        epoch: 1,
        snapshot: None,
        journal: Vec::new(),
        reminders: Vec::new(),
    };
    for journal in [
        vec![abort.clone()],
        vec![start(2, None), commit, abort.clone()],
        vec![start(2, None), abort.clone(), abort],
    ] {
        loaded.journal = journal;
        assert!(matches!(
            JournalReplayCursor::from_loaded(&loaded, 0),
            Err(GrainError::Storage(StorageError::CorruptData(_)))
        ));
    }
}

#[test]
fn replay_rejects_bad_turn_relationships_above_snapshot_frontier() {
    let start = JournalRecord::TurnStart {
        turn_seq: 2,
        schema: 1,
        request_id: None,
        kind: JournalTurnKind::Call,
        payload: Vec::new(),
    };
    let commit = JournalRecord::TurnCommit {
        turn_seq: 2,
        reply_bytes: Vec::new(),
    };
    let effect = JournalRecord::EffectCompletion {
        turn_seq: 2,
        effect_idx: 0,
        result_bytes: Vec::new(),
    };
    let next = JournalRecord::TurnStart {
        turn_seq: 3,
        schema: 1,
        request_id: None,
        kind: JournalTurnKind::Call,
        payload: Vec::new(),
    };
    let mut loaded = dreamvm_core_actor::grain::LoadedGrainRecord {
        epoch: 1,
        snapshot: Some(build_snapshot_record(
            GrainEpoch(1),
            1,
            1,
            SnapshotPayloadKind::OpaqueBytes,
            Vec::new(),
            &RequestDedupRing::new(0),
        )),
        journal: Vec::new(),
        reminders: Vec::new(),
    };
    for journal in [
        vec![commit.clone()],
        vec![start.clone(), start.clone()],
        vec![start.clone(), next],
        vec![start.clone(), commit.clone(), commit.clone()],
        vec![start, commit, effect],
    ] {
        loaded.journal = journal;
        assert!(matches!(
            JournalReplayCursor::from_loaded(&loaded, 0),
            Err(GrainError::Storage(StorageError::CorruptData(_)))
        ));
    }
}

#[test]
fn repeating_reminder_ack_retry_accepts_an_already_applied_advance() {
    let store = InMemoryGrainStore::new();
    let key = GrainKey::from_static("reminder", b"retry");
    let other = GrainKey::from_static("reminder", b"other");
    let id = ReminderId(1);
    let epoch = GrainEpoch(store.fence_bump_and_load(&key, 0).unwrap().epoch);
    store.fence_bump_and_load(&other, 0).unwrap();
    let reminder = ReminderRecord {
        reminder_id: id,
        name: "repeat".into(),
        schedule: ReminderSchedule::Repeating {
            next_due_epoch_ms: 10,
            interval_ms: 10,
        },
        payload: Vec::new(),
    };
    store.put_reminder(&other, epoch.0, &reminder).unwrap();
    let mut scheduler = ReminderScheduler::new();
    scheduler
        .register_and_persist(&store, key.clone(), epoch, reminder)
        .unwrap();
    let (due, _) = scheduler.poll_due(10);
    assert_eq!(due.len(), 1);
    assert_eq!(
        scheduler.ack_delivery(&store, &other, epoch, id, due[0].lease),
        Err(GrainError::ReminderNotFound(id))
    );
    assert_eq!(
        store.ack_or_advance_reminder(&other, epoch.0, id, 10, Some(15)),
        Ok(true),
        "acknowledging the wrong owner must not advance its record"
    );

    store.faults().inject(
        Some(FaultOp::AckReminder),
        Some(key.clone()),
        1,
        FaultAction::FailIo("ack reply lost".into()),
    );
    assert!(
        scheduler
            .ack_delivery(&store, &key, epoch, id, due[0].lease)
            .is_err()
    );
    assert_eq!(
        store.ack_or_advance_reminder(&key, epoch.0, id, 10, Some(20)),
        Ok(true)
    );

    let (dispatches, retries) = scheduler.poll_due(10);
    assert!(dispatches.is_empty());
    assert_eq!(retries.len(), 1);
    scheduler
        .ack_delivery(&store, &key, epoch, id, retries[0].lease)
        .unwrap();
    assert_eq!(scheduler.peek_next_due_ms(), Some(20));
    assert_eq!(scheduler.poll_due(20).0.len(), 1);
}

#[test]
fn fs_wal_purge_grain_reclaims_state_fences_stale_epoch_and_enforces_owner_permissions() {
    let dir = TempDirGuard::new("purge_grain");
    let store = FsWalGrainStore::open(&dir.0).expect("open fs wal");

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let root_mode = std::fs::metadata(&dir.0)
            .expect("root meta")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(root_mode, 0o700, "WAL root dir must be 0700");
        let lock_mode = std::fs::metadata(dir.0.join("store.lock"))
            .expect("lock meta")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(lock_mode, 0o600, "store.lock must be 0600");
    }

    let key = GrainKey::from_static("mock_stripe", b"lease-alpha");
    assert!(!store.has_state(&key).expect("has_state absent"));
    assert!(!store.purge_grain(&key).expect("purge absent"));

    let loaded = store.fence_bump_and_load(&key, 0).expect("fence 1");
    assert_eq!(loaded.epoch, 1);
    assert!(!store.has_state(&key).expect("has_state fence-only"));

    let big_payload = vec![b'x'; 256 * 1024];
    let snap = build_snapshot_record(
        GrainEpoch(1),
        4,
        1,
        SnapshotPayloadKind::OpaqueBytes,
        big_payload,
        &RequestDedupRing::new(8),
    );
    store
        .put_snapshot(&key, 1, &snap, 4)
        .expect("put 256KiB snapshot");
    assert!(store.has_state(&key).expect("has_state active"));
    store
        .put_reminder(
            &key,
            1,
            &ReminderRecord {
                reminder_id: ReminderId(77),
                name: "idle".into(),
                schedule: ReminderSchedule::OneShot {
                    due_epoch_ms: 99_999,
                },
                payload: vec![1, 2, 3],
            },
        )
        .expect("put reminder");

    let wal_before = store.wal_file_len(&key).expect("wal len before");
    assert!(wal_before >= 256 * 1024);

    assert!(store.purge_grain(&key).expect("purge active"));
    assert!(!store.has_state(&key).expect("has_state purged"));

    // Stale writer from epoch 1 must be fenced off immediately!
    let stale_err = store
        .append_journal(
            &key,
            1,
            &[JournalRecord::TurnCommit {
                turn_seq: 5,
                reply_bytes: vec![9],
            }],
        )
        .expect_err("epoch 1 must be stale after purge");
    assert!(matches!(stale_err, StorageError::StaleEpoch(_)));

    // WAL compaction must have reclaimed the 256 KiB snapshot on disk.
    let wal_after = store.wal_file_len(&key).expect("wal len after");
    assert!(
        wal_after < 4096,
        "expected compacted fence-only WAL (< 4 KiB), got {wal_after} bytes"
    );

    // Reopen store from disk and verify rehydration gets monotonic epoch 3 with empty state!
    drop(store);
    let reopened = FsWalGrainStore::open(&dir.0).expect("reopen fs wal");
    let rehydrated = reopened.fence_bump_and_load(&key, 0).expect("rehydrate");
    assert_eq!(rehydrated.epoch, 3);
    assert!(rehydrated.snapshot.is_none());
    assert!(rehydrated.journal.is_empty());
    assert!(rehydrated.reminders.is_empty());
}

/// A crash that tears the branch merge's WAL frame leaves none of the merge: the branch is
/// still stored and unsealed, and the main copy has no merged snapshot.
#[test]
fn wal_torn_branch_merge_frame_replays_as_no_merge() {
    let dir = TempDirGuard::new("torn_branch_merge");
    let key = GrainKey::from_static("hits", b"api");
    let store = FsWalGrainStore::open(&dir.0).expect("open");
    let epoch = store.fence_bump_and_load(&key, 1).expect("fence").epoch;
    let branch_id = BranchId(91);
    let branch = BranchRecord {
        branch_id,
        origin_epoch: epoch,
        schema: 1,
        snapshot: None,
        journal_entries: Vec::new(),
        meta: BranchMeta {
            branch_id,
            created_epoch_ms: 1,
            node_name: "cut@n3".into(),
            creation: 1,
        },
    };
    store.put_branch(&key, &branch).expect("branch");
    let before_merge = store.wal_file_len(&key).expect("len");
    let merged = SnapshotRecord {
        epoch,
        last_turn_seq: 1,
        schema: 1,
        payload_kind: SnapshotPayloadKind::OpaqueBytes,
        bytes: b"merged".to_vec(),
        dedup_entries: Vec::new(),
    };
    store
        .merge_branches(
            &key,
            epoch,
            Some((&merged, 1)),
            std::slice::from_ref(&branch),
        )
        .expect("merge");
    let wal = store.wal_path_for_key(&key);
    let after_merge = store.wal_file_len(&key).expect("len");
    assert!(after_merge > before_merge);
    drop(store);

    // Cut the merge frame short, as a crash mid-write would.
    OpenOptions::new()
        .write(true)
        .open(&wal)
        .expect("open wal")
        .set_len(after_merge - 3)
        .expect("truncate");

    let store = FsWalGrainStore::open(&dir.0).expect("reopen");
    assert_eq!(
        store.list_branches(&key).expect("list"),
        vec![branch.clone()]
    );
    assert!(
        store
            .fence_bump_and_load(&key, 1)
            .expect("load")
            .snapshot
            .is_none()
    );
    store
        .put_branch(&key, &branch)
        .expect("the branch is not sealed");
}

#[test]
fn journal_replace_is_one_fenced_write_on_both_stores() {
    let dir = TempDirGuard::new("journal_replace");
    let key = GrainKey::from_static("ledger", b"acct");
    let turn = |seq: u64, schema: u32, payload: &[u8]| JournalRecord::TurnStart {
        turn_seq: seq,
        schema,
        request_id: None,
        kind: JournalTurnKind::Call,
        payload: payload.to_vec(),
    };
    let check = |store: &dyn GrainStorageAdapter| {
        let epoch = store.fence_bump_and_load(&key, 1).expect("fence").epoch;
        let snapshot = |schema: u32, bytes: &[u8]| SnapshotRecord {
            epoch,
            last_turn_seq: 1,
            schema,
            payload_kind: SnapshotPayloadKind::OpaqueBytes,
            bytes: bytes.to_vec(),
            dedup_entries: Vec::new(),
        };
        store
            .put_snapshot(&key, epoch, &snapshot(1, b"old"), 1)
            .expect("snapshot");
        store
            .append_journal(&key, epoch, &[turn(2, 1, b"a"), turn(3, 1, b"b")])
            .expect("journal");

        // A replacement that does not follow the snapshot writes nothing.
        assert!(matches!(
            store.replace_snapshot_and_journal(&key, epoch, None, &[turn(1, 2, b"x")]),
            Err(StorageError::NonMonotonicJournal { .. })
        ));
        assert!(matches!(
            store.replace_snapshot_and_journal(&key, epoch + 1, None, &[]),
            Err(StorageError::StaleEpoch(_))
        ));
        let replacement = [turn(2, 2, b"A"), turn(3, 2, b"B")];
        store
            .replace_snapshot_and_journal(&key, epoch, Some(&snapshot(2, b"new")), &replacement)
            .expect("replace");
        epoch
    };

    let mem = InMemoryGrainStore::new();
    check(&mem);
    let loaded = mem.fence_bump_and_load(&key, 1).expect("load");
    assert_eq!(loaded.snapshot.expect("snapshot").bytes, b"new");
    assert_eq!(loaded.journal, [turn(2, 2, b"A"), turn(3, 2, b"B")]);

    let store = FsWalGrainStore::open(&dir.0).expect("open");
    check(&store);
    drop(store);
    let store = FsWalGrainStore::open(&dir.0).expect("reopen");
    let loaded = store.fence_bump_and_load(&key, 1).expect("load");
    let snap = loaded.snapshot.expect("snapshot");
    assert_eq!((snap.schema, snap.bytes), (2, b"new".to_vec()));
    assert_eq!(loaded.journal, [turn(2, 2, b"A"), turn(3, 2, b"B")]);
}

#[test]
fn fs_wal_journal_replace_larger_than_one_frame_survives_reopen() {
    let dir = TempDirGuard::new("journal_replace_large");
    let key = GrainKey::from_static("ledger", b"big");
    let half_frame = vec![9_u8; 33 * 1024 * 1024];
    let turn = |payload: &[u8]| JournalRecord::TurnStart {
        turn_seq: 2,
        schema: 2,
        request_id: None,
        kind: JournalTurnKind::Call,
        payload: payload.to_vec(),
    };
    let config = || FsWalConfig {
        fsync_on_write: false,
    };
    let store = FsWalGrainStore::open_with_config(&dir.0, config()).expect("open");
    let epoch = store.fence_bump_and_load(&key, 1).expect("fence").epoch;
    let snapshot = |bytes: &[u8]| SnapshotRecord {
        epoch,
        last_turn_seq: 1,
        schema: 2,
        payload_kind: SnapshotPayloadKind::OpaqueBytes,
        bytes: bytes.to_vec(),
        dedup_entries: Vec::new(),
    };
    store
        .put_snapshot(&key, epoch, &snapshot(b"old"), 1)
        .expect("snapshot");
    store
        .append_journal(&key, epoch, &[turn(b"old")])
        .expect("journal");

    // Together the snapshot and journal exceed one WAL frame, though each fits on its own.
    store
        .replace_snapshot_and_journal(
            &key,
            epoch,
            Some(&snapshot(&half_frame)),
            &[turn(&half_frame)],
        )
        .expect("replace");
    drop(store);

    let store = FsWalGrainStore::open_with_config(&dir.0, config()).expect("reopen");
    let loaded = store.fence_bump_and_load(&key, 1).expect("load");
    assert_eq!(
        loaded.snapshot.expect("snapshot").bytes.len(),
        half_frame.len()
    );
    assert_eq!(loaded.journal, [turn(&half_frame)]);
}

/// Branch IDs from different nodes differ even where the node names' short hashes agree:
/// these two names once minted the same ID at creation 1, sequence 1, so their branches of
/// one key shared a store slot.
#[test]
fn branch_ids_from_different_nodes_differ() {
    let a = BranchId::mint("grainc3b4ee77103d@localhost", 1, 1);
    let b = BranchId::mint("grain6a19c1ab93c3@localhost", 1, 1);
    assert_ne!(a, b);
    assert_ne!(a, BranchId::mint("grainc3b4ee77103d@localhost", 2, 1));
    assert_ne!(a, BranchId::mint("grainc3b4ee77103d@localhost", 1, 2));
    assert_eq!(a, BranchId::mint("grainc3b4ee77103d@localhost", 1, 1));
}

/// A store's ID names its records: separate stores, in memory or on disk, report different
/// process-local IDs, and one store always reports the same one.
#[test]
fn store_ids_follow_the_stored_records() {
    let (a, b) = (InMemoryGrainStore::new(), InMemoryGrainStore::new());
    assert_ne!(a.store_id(), b.store_id());
    assert_eq!(a.store_id(), a.store_id());
    assert!(matches!(a.store_id(), StoreId::ProcessLocal(_)));

    let dir = TempDirGuard::new("store-id");
    let fs = FsWalGrainStore::open(&dir.0).expect("open");
    assert_eq!(fs.store_id(), fs.store_id());
    assert_ne!(fs.store_id(), a.store_id());
}

#[test]
fn purge_grain_fences_minority_branches_by_origin_epoch_across_reopen_and_compaction() {
    let key = GrainKey::from_static("cart", b"purge-fence-1");

    let run_check = |store: &dyn GrainStorageAdapter| {
        let ep1 = store.fence_bump_and_load(&key, 1).expect("ep1").epoch;
        assert_eq!(store.current_epoch(&key).expect("cur"), ep1);

        // Pre-purge branch written before purge.
        let b_before = BranchId(1001);
        let rec_before = BranchRecord {
            branch_id: b_before,
            origin_epoch: ep1,
            schema: 1,
            snapshot: None,
            journal_entries: Vec::new(),
            meta: BranchMeta {
                branch_id: b_before,
                created_epoch_ms: 10,
                node_name: "n2@localhost".into(),
                creation: 1,
            },
        };
        store
            .put_branch(&key, &rec_before)
            .expect("pre-purge write");

        // Purge advances epoch and establishes purged_epoch.
        assert!(store.purge_grain(&key).expect("purge"));
        let purge_ep = store.current_epoch(&key).expect("post-purge epoch");
        assert!(purge_ep > ep1);

        // Existing pre-purge branch is sealed.
        assert_eq!(
            store.put_branch(&key, &rec_before),
            Err(StorageError::BranchSealed)
        );

        // Unseen minority branch created before purge (origin_epoch == ep1 < purge_ep) is ALSO
        // rejected with BranchSealed so pre-purge state can never be resurrected!
        let b_unseen = BranchId(1002);
        let rec_unseen = BranchRecord {
            branch_id: b_unseen,
            origin_epoch: ep1,
            schema: 1,
            snapshot: None,
            journal_entries: Vec::new(),
            meta: BranchMeta {
                branch_id: b_unseen,
                created_epoch_ms: 11,
                node_name: "n3@localhost".into(),
                creation: 1,
            },
        };
        assert_eq!(
            store.put_branch(&key, &rec_unseen),
            Err(StorageError::BranchSealed)
        );

        // A fresh branch created AFTER the purge (origin_epoch >= purge_ep) succeeds.
        let b_after = BranchId(1003);
        let rec_after = BranchRecord {
            branch_id: b_after,
            origin_epoch: purge_ep,
            schema: 1,
            snapshot: None,
            journal_entries: Vec::new(),
            meta: BranchMeta {
                branch_id: b_after,
                created_epoch_ms: 12,
                node_name: "n3@localhost".into(),
                creation: 1,
            },
        };
        store
            .put_branch(&key, &rec_after)
            .expect("post-purge branch");
        (ep1, purge_ep, rec_unseen)
    };

    // 1. InMemoryGrainStore
    let mem = InMemoryGrainStore::new();
    assert!(!mem.is_blocking_io());
    let _ = run_check(&mem);

    // 2. FsWalGrainStore across reopen and WAL compaction
    let dir = TempDirGuard::new("purge-fence-wal");
    let (ep1, _purge_ep, rec_unseen) = {
        let fs = FsWalGrainStore::open(&dir.0).expect("open");
        assert!(fs.is_blocking_io());
        run_check(&fs)
    };
    let reopened = FsWalGrainStore::open(&dir.0).expect("reopen");
    assert_eq!(
        reopened.put_branch(&key, &rec_unseen),
        Err(StorageError::BranchSealed),
        "purged_epoch must survive WAL reopen"
    );

    // Trigger WAL compaction by superseding snapshots, then reopen again.
    let ep_live = reopened.fence_bump_and_load(&key, 1).expect("live").epoch;
    let bulky = vec![0x5Au8; 4096];
    for seq in 1..=8 {
        let snap = SnapshotRecord {
            epoch: ep_live,
            last_turn_seq: seq,
            schema: 1,
            payload_kind: SnapshotPayloadKind::OpaqueBytes,
            bytes: bulky.clone(),
            dedup_entries: Vec::new(),
        };
        reopened
            .put_snapshot(&key, ep_live, &snap, seq)
            .expect("put_snapshot");
    }
    drop(reopened);

    let after_compact = FsWalGrainStore::open(&dir.0).expect("reopen after compact");
    assert_eq!(
        after_compact.put_branch(&key, &rec_unseen),
        Err(StorageError::BranchSealed),
        "purged_epoch must survive WAL compaction and reopen (origin_epoch={ep1})"
    );
    let loaded = after_compact.fence_bump_and_load(&key, 1).expect("reload");
    assert_eq!(loaded.snapshot.expect("snap").bytes, bulky);
}

#[test]
fn kway_list_keys_by_type_paginates_sorted_across_all_64_shards() {
    let dir = TempDirGuard::new("kway-list");
    let mem = InMemoryGrainStore::new();
    let fs = FsWalGrainStore::open_with_config(
        &dir.0,
        FsWalConfig {
            fsync_on_write: false,
        },
    )
    .expect("open");

    let target = Atom::from_static("orders");
    let other = Atom::from_static("users");
    let mut expected = Vec::new();
    for i in 0..150u32 {
        let k = GrainKey::new(target.clone(), format!("ord-{i:04}").into_bytes());
        mem.fence_bump_and_load(&k, 1).expect("mem");
        fs.fence_bump_and_load(&k, 1).expect("fs");
        expected.push(k);
        let o = GrainKey::new(other.clone(), format!("usr-{i:04}").into_bytes());
        mem.fence_bump_and_load(&o, 1).expect("mem other");
        fs.fence_bump_and_load(&o, 1).expect("fs other");
    }
    expected.sort();

    for store in [&mem as &dyn GrainStorageAdapter, &fs] {
        let mut collected = Vec::new();
        let mut cursor = 0u64;
        loop {
            let page = store
                .list_keys_by_type(&target, cursor, 17)
                .expect("list page");
            collected.extend(page.keys);
            match page.next_cursor {
                Some(next) => cursor = next,
                None => break,
            }
        }
        assert_eq!(collected, expected);
    }
}

#[test]
fn reminder_occurrence_id_distinguishes_repeating_firings_and_is_deterministic() {
    let id = ReminderId(0x0123_4567_89ab_cdef_fedc_ba98_7654_3210);
    let occ1 = reminder_occurrence_id(id, 10_000);
    let occ1_again = reminder_occurrence_id(id, 10_000);
    let occ2 = reminder_occurrence_id(id, 20_000);
    let other_id = reminder_occurrence_id(ReminderId(id.0 + 1), 10_000);
    assert_eq!(occ1, occ1_again);
    assert_ne!(occ1, occ2);
    assert_ne!(occ1, other_id);
}

#[test]
fn fs_wal_preserves_turn_seq_zero_journal_entry_before_prune() {
    let dir = TempDirGuard::new("turn_seq_zero");
    let key = GrainKey::from_static("seq_zero", b"k0");
    let config = FsWalConfig {
        fsync_on_write: false,
    };
    let store = FsWalGrainStore::open_with_config(&dir.0, config.clone()).expect("open");
    let ep1 = store.fence_bump_and_load(&key, 0).expect("fence 1").epoch;
    let entries = vec![
        JournalRecord::TurnStart {
            turn_seq: 0,
            schema: 1,
            request_id: None,
            kind: JournalTurnKind::Call,
            payload: b"req0".to_vec(),
        },
        JournalRecord::TurnCommit {
            turn_seq: 0,
            reply_bytes: b"rep0".to_vec(),
        },
    ];
    store
        .append_journal(&key, ep1, &entries)
        .expect("append turn_seq 0");

    // In-process reload before any snapshot prune must retain turn_seq == 0.
    let loaded1 = store.fence_bump_and_load(&key, ep1 + 1).expect("reload 1");
    assert_eq!(loaded1.journal, entries);
    drop(store);

    // Reopening from disk must also retain turn_seq == 0.
    let reopened = FsWalGrainStore::open_with_config(&dir.0, config.clone()).expect("reopen");
    let loaded2 = reopened
        .fence_bump_and_load(&key, loaded1.epoch + 1)
        .expect("reload 2");
    assert_eq!(loaded2.journal, entries);

    // Explicitly pruning through turn_seq == 0 removes turn_seq == 0 cleanly.
    let snap = build_snapshot_record(
        GrainEpoch(loaded2.epoch),
        0,
        1,
        SnapshotPayloadKind::OpaqueBytes,
        b"state0".to_vec(),
        &RequestDedupRing::new(8),
    );
    reopened
        .put_snapshot(&key, loaded2.epoch, &snap, 0)
        .expect("put_snapshot prune 0");
    let loaded3 = reopened
        .fence_bump_and_load(&key, loaded2.epoch + 1)
        .expect("reload 3");
    assert!(loaded3.journal.is_empty());
    assert_eq!(loaded3.snapshot.expect("snap").bytes, b"state0");
    drop(reopened);

    let after_prune = FsWalGrainStore::open_with_config(&dir.0, config).expect("reopen pruned");
    let loaded4 = after_prune
        .fence_bump_and_load(&key, loaded3.epoch + 1)
        .expect("reload 4");
    assert!(loaded4.journal.is_empty());
    assert_eq!(loaded4.snapshot.expect("snap").bytes, b"state0");
}

/// The typed error chain: stale-epoch errors expose their cause through
/// `Error::source` downcasts, `GrainError::Storage` exposes its inner
/// `StorageError`, and root-cause variants expose nothing.
#[test]
fn grain_errors_chain_typed_causes_through_source() {
    use core::error::Error;

    let stale = StaleEpoch {
        attempted_epoch: 1,
        current_epoch: 2,
    };

    let storage = StorageError::StaleEpoch(stale);
    let source = (&storage as &dyn Error)
        .source()
        .and_then(|e| e.downcast_ref::<StaleEpoch>())
        .expect("StorageError::StaleEpoch must source its StaleEpoch cause");
    assert_eq!(source, &stale);

    for grain in [
        GrainError::StaleEpoch(stale),
        GrainError::from(StorageError::StaleEpoch(stale)),
    ] {
        let source = (&grain as &dyn Error)
            .source()
            .and_then(|e| e.downcast_ref::<StaleEpoch>())
            .expect("a stale-epoch GrainError must source its StaleEpoch cause");
        assert_eq!(source, &stale);
    }

    let source = (&GrainError::Storage(StorageError::NotFound) as &dyn Error)
        .source()
        .and_then(|e| e.downcast_ref::<StorageError>())
        .expect("GrainError::Storage must source its StorageError cause");
    assert_eq!(source, &StorageError::NotFound);

    assert!(
        (&GrainError::MinorityPartition as &dyn Error)
            .source()
            .is_none(),
        "a root-cause variant must have no source"
    );
}

fn turn_start(turn_seq: u64, schema: u32) -> JournalRecord {
    JournalRecord::TurnStart {
        turn_seq,
        schema,
        request_id: None,
        kind: JournalTurnKind::Cast,
        payload: vec![turn_seq as u8],
    }
}

fn turn_commit(turn_seq: u64) -> JournalRecord {
    JournalRecord::TurnCommit {
        turn_seq,
        reply_bytes: Vec::new(),
    }
}

fn snapshot_at(epoch: u64, last_turn_seq: u64, schema: u32) -> SnapshotRecord {
    SnapshotRecord {
        epoch,
        last_turn_seq,
        schema,
        payload_kind: SnapshotPayloadKind::OpaqueBytes,
        bytes: format!("state@{epoch}/{last_turn_seq}").into_bytes(),
        dedup_entries: Vec::new(),
    }
}

/// Byte offsets of the WAL frames in `bytes`.
fn wal_frame_offsets(bytes: &[u8]) -> Vec<usize> {
    let mut offsets = Vec::new();
    let mut at = 0;
    while at < bytes.len() {
        assert_eq!(&bytes[at..at + 4], b"GWAL");
        offsets.push(at);
        let len = u32::from_le_bytes(bytes[at + 8..at + 12].try_into().unwrap());
        at += 16 + len as usize;
    }
    offsets
}

/// Recompute the checksum of the edited WAL frame at `at`.
fn fix_wal_crc(bytes: &mut [u8], at: usize) {
    let len = u32::from_le_bytes(bytes[at + 8..at + 12].try_into().unwrap());
    let crc = crc32fast::hash(&bytes[at + 16..at + 16 + len as usize]);
    bytes[at + 12..at + 16].copy_from_slice(&crc.to_le_bytes());
}

/// Version 4 encodes the records version 3 had the same way, so relabelling their frames
/// gives the bytes a version 3 store wrote. Such a log recovers, and new frames join it.
#[test]
fn fs_wal_recovers_a_version_3_log_and_appends_version_5_frames() {
    let dir = TempDirGuard::new("wal_v3");
    let key = GrainKey::from_static("versions", b"v3");
    let repeat = ReminderId(5);
    let wal = {
        let store = FsWalGrainStore::open(&dir.0).unwrap();
        assert_eq!(store.fence_bump_and_load(&key, 0).unwrap().epoch, 1);
        let records = [
            turn_start(1, 1),
            turn_commit(1),
            turn_start(2, 1),
            turn_commit(2),
            turn_start(3, 1),
        ];
        store.append_journal(&key, 1, &records).unwrap();
        store
            .put_snapshot(&key, 1, &snapshot_at(1, 1, 1), 1)
            .unwrap();
        let reminder = ReminderRecord {
            reminder_id: repeat,
            name: "repeat".into(),
            schedule: ReminderSchedule::Repeating {
                next_due_epoch_ms: 10,
                interval_ms: 10,
            },
            payload: Vec::new(),
        };
        store.put_reminder(&key, 1, &reminder).unwrap();
        assert_eq!(
            store.ack_or_advance_reminder(&key, 1, repeat, 10, Some(20)),
            Ok(true)
        );
        store.wal_path_for_key(&key)
    };
    let mut bytes = fs::read(&wal).unwrap();
    let v3_frames = wal_frame_offsets(&bytes);
    for &at in &v3_frames {
        bytes[at + 4] = 3;
    }
    // Version 3 let a snapshot prune past its own turn: here through 2 instead of 1.
    let snapshot = v3_frames[2] + 16;
    let prune = snapshot + 1 + (4 + b"versions".len()) + (4 + b"v3".len()) + 8 + 1;
    assert_eq!((bytes[snapshot], bytes[prune]), (8, 1));
    bytes[prune] = 2;
    fix_wal_crc(&mut bytes, v3_frames[2]);
    // A version 4 store never writes such a prune.
    bytes[v3_frames[2] + 4] = 4;
    fs::write(&wal, &bytes).unwrap();
    assert_eq!(
        FsWalGrainStore::open(&dir.0).err(),
        Some(StorageError::CorruptData(
            "journal prune passes the snapshot turn sequence".into()
        ))
    );
    bytes[v3_frames[2] + 4] = 3;
    fs::write(&wal, &bytes).unwrap();

    let store = FsWalGrainStore::open(&dir.0).expect("recover version 3");
    store
        .fence_bump_and_snapshot_if_epoch(&key, 1, 2, 1, &snapshot_at(2, 1, 1))
        .unwrap();
    drop(store);
    let bytes = fs::read(&wal).unwrap();
    let versions: Vec<u8> = wal_frame_offsets(&bytes)
        .iter()
        .map(|at| bytes[at + 4])
        .collect();
    assert_eq!(versions, [vec![3; v3_frames.len()], vec![5]].concat());

    let loaded = FsWalGrainStore::open(&dir.0)
        .expect("recover a log of both versions")
        .fence_bump_and_load(&key, 0)
        .unwrap();
    assert_eq!(loaded.epoch, 3);
    assert_eq!(loaded.snapshot, Some(snapshot_at(2, 1, 1)));
    assert_eq!(loaded.journal, [turn_start(3, 1)]);
    assert_eq!(loaded.reminders[0].schedule.next_due_epoch_ms(), 20);
}

#[test]
fn fence_and_snapshot_is_conditional_and_one_write_on_both_stores() {
    let dir = TempDirGuard::new("fence_snapshot");
    let key = GrainKey::from_static("handoff", b"a");
    let mem = InMemoryGrainStore::new();
    let wal = FsWalGrainStore::open(&dir.0).unwrap();
    for store in [&mem as &dyn GrainStorageAdapter, &wal] {
        assert!(matches!(
            store.fence_bump_and_snapshot_if_epoch(&key, 0, 1, 0, &snapshot_at(1, 0, 1)),
            Err(StorageError::StaleEpoch(_))
        ));
        assert_eq!(store.fence_bump_and_load(&key, 7).unwrap().epoch, 7);
        let records = [turn_start(1, 1), turn_commit(1), turn_start(2, 1)];
        store.append_journal(&key, 7, &records).unwrap();
        for from in [6, 8] {
            assert_eq!(
                store.fence_bump_and_snapshot_if_epoch(
                    &key,
                    from,
                    from + 1,
                    1,
                    &snapshot_at(from + 1, 1, 1)
                ),
                Err(StorageError::StaleEpoch(StaleEpoch {
                    attempted_epoch: from,
                    current_epoch: 7,
                }))
            );
        }
        for (new_epoch, prune, snap) in [
            (9, 1, snapshot_at(9, 1, 1)), // Skips an epoch.
            (8, 1, snapshot_at(7, 1, 1)), // Snapshot from the old epoch.
            (8, 2, snapshot_at(8, 1, 1)), // Prunes a turn the snapshot lacks.
        ] {
            assert!(matches!(
                store.fence_bump_and_snapshot_if_epoch(&key, 7, new_epoch, prune, &snap),
                Err(StorageError::CorruptData(_))
            ));
        }
        assert_eq!(store.current_epoch(&key), Ok(7));
        store
            .append_journal(&key, 7, &[turn_commit(2)])
            .expect("a refused handoff leaves the owner writing");

        store
            .fence_bump_and_snapshot_if_epoch(&key, 7, 8, 2, &snapshot_at(8, 2, 1))
            .unwrap();
        assert_eq!(
            store.fence_bump_and_snapshot_if_epoch(&key, 8, 9, 1, &snapshot_at(9, 1, 1)),
            Err(StorageError::CorruptData(
                "snapshot turn sequence regresses".into()
            ))
        );
        assert_eq!(store.current_epoch(&key), Ok(8));
        assert!(matches!(
            store.append_journal(&key, 7, &[]),
            Err(StorageError::StaleEpoch(_))
        ));
        store
            .append_journal(&key, 8, &[])
            .expect("the new owner holds the fence");
    }
    mem.faults().inject(
        Some(FaultOp::FenceAndSnapshot),
        None,
        1,
        FaultAction::DropWrite,
    );
    assert!(matches!(
        mem.fence_bump_and_snapshot_if_epoch(&key, 8, 9, 2, &snapshot_at(9, 2, 1)),
        Err(StorageError::InjectedFault(_))
    ));
    assert_eq!(mem.current_epoch(&key), 8);
}

/// A crash around the handoff write leaves the old owner's records or the new owner's, never
/// a moved fence with the old snapshot.
#[test]
fn fs_wal_torn_fence_and_snapshot_recovers_as_all_or_nothing() {
    let dir = TempDirGuard::new("torn_fence_snapshot");
    let key = GrainKey::from_static("handoff", b"crash");
    let store = FsWalGrainStore::open(&dir.0).unwrap();
    store.fence_bump_and_load(&key, 0).unwrap();
    let records = [turn_start(1, 1), turn_commit(1)];
    store.append_journal(&key, 1, &records).unwrap();
    let before = store.wal_file_len(&key).unwrap() as usize;
    store
        .fence_bump_and_snapshot_if_epoch(&key, 1, 2, 1, &snapshot_at(2, 1, 1))
        .unwrap();
    let wal = store.wal_path_for_key(&key);
    drop(store);
    let full = fs::read(&wal).unwrap();
    assert!(full.len() > before);

    for cut in [before, before + 5, full.len() - 1, full.len()] {
        fs::write(&wal, &full[..cut]).unwrap();
        let store = FsWalGrainStore::open(&dir.0).expect("reopen");
        let epoch = store.current_epoch(&key).unwrap();
        let loaded = store.fence_bump_and_load(&key, 0).unwrap();
        if cut == full.len() {
            assert_eq!(epoch, 2);
            assert_eq!(loaded.snapshot, Some(snapshot_at(2, 1, 1)));
            assert!(loaded.journal.is_empty());
        } else {
            assert_eq!(epoch, 1, "cut at {cut}");
            assert_eq!(loaded.snapshot, None);
            assert_eq!(loaded.journal, records);
        }
    }

    // A bad checksum on the last frame is a torn write; with a frame after it, corruption.
    let mut bad_crc = full.clone();
    *bad_crc.last_mut().unwrap() ^= 1;
    fs::write(&wal, &bad_crc).unwrap();
    let store = FsWalGrainStore::open(&dir.0).expect("a torn last frame");
    assert_eq!(store.current_epoch(&key), Ok(1));
    drop(store);
    assert_eq!(fs::read(&wal).unwrap(), full[..before]);
    bad_crc.extend_from_slice(&full[..before]);
    fs::write(&wal, &bad_crc).unwrap();
    assert!(matches!(
        FsWalGrainStore::open(&dir.0).err(),
        Some(StorageError::CorruptData(msg)) if msg.contains("CRC32 mismatch")
    ));

    // Version 3 had no such record.
    let mut v3 = full.clone();
    v3[before + 4] = 3;
    fs::write(&wal, &v3).unwrap();
    assert_eq!(
        FsWalGrainStore::open(&dir.0).err(),
        Some(StorageError::CorruptData(
            "WAL format version 3 has no FenceAndSnapshot record".into()
        ))
    );

    // A second handoff frame whose snapshot goes back a turn, which no store writes.
    let mut regressed = [&full[..], &full[before..]].concat();
    let fields = full.len() + 16 + 1 + (4 + b"handoff".len()) + (4 + b"crash".len());
    // Old and new epoch, prune, then the snapshot's epoch and turn.
    for (field, (old, new)) in [(1, 2), (2, 3), (1, 0), (2, 3), (1, 0)]
        .into_iter()
        .enumerate()
    {
        let at = fields + field * 8;
        assert_eq!(regressed[at], old);
        regressed[at] = new;
    }
    fix_wal_crc(&mut regressed, full.len());
    fs::write(&wal, &regressed).unwrap();
    assert_eq!(
        FsWalGrainStore::open(&dir.0).err(),
        Some(StorageError::CorruptData(
            "snapshot turn sequence regresses".into()
        ))
    );
}

#[test]
fn rewrite_fence_moves_only_for_an_older_stored_schema() {
    let dir = TempDirGuard::new("rewrite_fence");
    let mem = InMemoryGrainStore::new();
    let wal = FsWalGrainStore::open(&dir.0).unwrap();
    let key = |id: &'static [u8]| GrainKey::from_static("rewrite", id);
    for store in [&mem as &dyn GrainStorageAdapter, &wal] {
        let rewrite = |id, target| store.fence_bump_and_load_if_rewrite_needed(&key(id), target, 1);
        let current = |id| store.current_epoch(&key(id)).unwrap();

        assert_eq!(rewrite(b"absent", 2), Ok(RewriteLoadOutcome::UpToDate));
        let keys = store.list_keys_by_type(&Atom::from_static("rewrite"), 0, 10);
        assert!(keys.unwrap().keys.is_empty(), "the check created a record");

        // A snapshot and journal at the target, and the same records seen from other targets.
        store.fence_bump_and_load(&key(b"snap"), 0).unwrap();
        store
            .put_snapshot(&key(b"snap"), 1, &snapshot_at(1, 1, 2), 1)
            .unwrap();
        store
            .append_journal(&key(b"snap"), 1, &[turn_start(2, 2)])
            .unwrap();
        assert_eq!(rewrite(b"snap", 2), Ok(RewriteLoadOutcome::UpToDate));
        assert_eq!(
            rewrite(b"snap", 1),
            Ok(RewriteLoadOutcome::NewerSchema { found_schema: 2 })
        );
        assert_eq!(current(b"snap"), 1);
        let Ok(RewriteLoadOutcome::FencedForRewrite(loaded)) = rewrite(b"snap", 3) else {
            panic!("an older snapshot needs a rewrite");
        };
        assert_eq!((loaded.epoch, current(b"snap")), (2, 2));
        assert_eq!(loaded.snapshot, Some(snapshot_at(1, 1, 2)));
        assert_eq!(loaded.journal, [turn_start(2, 2)]);

        // No snapshot: only the journal says the schema is old.
        store.fence_bump_and_load(&key(b"journal"), 0).unwrap();
        let records = [turn_start(1, 1), turn_commit(1), turn_start(2, 2)];
        store.append_journal(&key(b"journal"), 1, &records).unwrap();
        let Ok(RewriteLoadOutcome::FencedForRewrite(loaded)) = rewrite(b"journal", 2) else {
            panic!("an older journal turn needs a rewrite");
        };
        assert_eq!((loaded.epoch, loaded.snapshot), (2, None));
        assert_eq!(loaded.journal, records);

        // Mixed: the newer turn refuses the rewrite the older snapshot asks for.
        store.fence_bump_and_load(&key(b"mixed"), 0).unwrap();
        store
            .put_snapshot(&key(b"mixed"), 1, &snapshot_at(1, 1, 1), 1)
            .unwrap();
        store
            .append_journal(&key(b"mixed"), 1, &[turn_start(2, 4)])
            .unwrap();
        assert_eq!(
            rewrite(b"mixed", 3),
            Ok(RewriteLoadOutcome::NewerSchema { found_schema: 4 })
        );
        assert_eq!(current(b"mixed"), 1);
    }
    drop(wal);
    let wal = FsWalGrainStore::open(&dir.0).expect("reopen");
    let epoch = |id| GrainStorageAdapter::current_epoch(&wal, &key(id)).unwrap();
    assert_eq!((epoch(b"snap"), epoch(b"mixed")), (2, 1));
}

#[test]
fn snapshots_cannot_prune_turns_they_do_not_cover_on_both_stores() {
    let dir = TempDirGuard::new("prune_bound");
    let key = GrainKey::from_static("prune", b"a");
    let mem = InMemoryGrainStore::new();
    let wal = FsWalGrainStore::open(&dir.0).unwrap();
    for store in [&mem as &dyn GrainStorageAdapter, &wal] {
        store.fence_bump_and_load(&key, 0).unwrap();
        let records = [turn_start(1, 1), turn_commit(1), turn_start(2, 1)];
        store.append_journal(&key, 1, &records).unwrap();
        let snap = snapshot_at(1, 1, 1);
        let refused =
            StorageError::CorruptData("journal prune passes the snapshot turn sequence".into());
        assert_eq!(store.put_snapshot(&key, 1, &snap, 2), Err(refused.clone()));
        assert_eq!(
            store.merge_branches(&key, 1, Some((&snap, 2)), &[]),
            Err(refused)
        );
        let loaded = store.fence_bump_and_load(&key, 0).unwrap();
        assert_eq!((loaded.snapshot, loaded.journal), (None, records.to_vec()));
        store
            .put_snapshot(&key, 2, &snapshot_at(2, 1, 1), 1)
            .expect("pruning through the snapshot's own turn");
    }
}

#[test]
fn pending_dedup_receipt_joins_the_snapshot_without_being_recorded() {
    let reply = |n: u8| -> Arc<[u8]> { Arc::from([n].as_slice()) };
    for capacity in 0..4 {
        let mut ring = RequestDedupRing::new(capacity);
        ring.record(DedupKey::Call(RequestId(1)), reply(1));
        ring.record(DedupKey::Call(RequestId(2)), reply(2));
        let before = ring.snapshot_entries();
        assert_eq!(ring.snapshot_entries_with(None, &[9]), before);
        for pending in [
            DedupKey::Call(RequestId(1)),
            DedupKey::Call(RequestId(3)),
            DedupKey::Reminder(RequestId(1)),
        ] {
            let mut recorded = ring.clone();
            recorded.record(pending, reply(9));
            assert_eq!(
                ring.snapshot_entries_with(Some(pending), &[9]),
                recorded.snapshot_entries(),
                "capacity {capacity}, {pending:?}"
            );
            assert_eq!(ring.snapshot_entries(), before);
        }
    }
}

#[test]
fn coalesced_waiters_are_capped_after_dropping_cancelled_ones() {
    let mut ring = RequestDedupRing::new(1);
    let mut inflight = InFlightDedup::<usize>::new();
    let id = RequestId(1);
    let mut pruned = Vec::new();
    let mut admit = |waiter, cancelled: &[usize]| {
        inflight.admit_or_coalesce_with(
            &mut ring,
            id,
            waiter,
            |w| cancelled.contains(w),
            &mut pruned,
        )
    };
    assert_eq!(admit(0, &[]), Ok(DedupAdmission::ExecutePrimary));
    for waiter in 1..MAX_COALESCED_WAITERS {
        assert_eq!(admit(waiter, &[]), Ok(DedupAdmission::CoalescedInFlight));
    }
    assert_eq!(
        admit(1000, &[]),
        Err(1000),
        "a full request refuses a retry"
    );
    // The primary's caller and one retry gave up: the turn still runs, with room for two.
    for waiter in [1001, 1002] {
        assert_eq!(
            admit(waiter, &[0, 7]),
            Ok(DedupAdmission::CoalescedInFlight)
        );
    }
    assert_eq!(admit(1003, &[0, 7]), Err(1003));

    let waiters = inflight.complete(&mut ring, id, &Ok(Arc::from(&b"done"[..])));
    assert_eq!(waiters.len(), MAX_COALESCED_WAITERS);
    assert!(!waiters.contains(&0) && !waiters.contains(&7));
    assert_eq!(pruned, [0, 7], "cancelled waiters go to the caller to drop");
    assert!(waiters.ends_with(&[1001, 1002]));
}

#[test]
fn effect_steps_release_the_cursor_and_an_abandoned_write_poisons_it() {
    let store = InMemoryGrainStore::new();
    let key = GrainKey::from_static("effects", b"a");
    let journal = DurabilityMode::Journal;
    let loaded = store.fence_bump_and_load(&key, 0).unwrap();
    let epoch = GrainEpoch(loaded.epoch);
    let (mut cursor, _) = JournalReplayCursor::from_loaded(&loaded, 0).unwrap();
    let seq = cursor.begin_live_turn(true).unwrap();
    store
        .append_journal(&key, epoch.0, &[turn_start(seq, 1)])
        .unwrap();
    let live = |step| match step {
        Ok(EffectStep::Live(effect)) => effect,
        other => panic!("expected a live effect, got {other:?}"),
    };

    // An effect dropped inside its callback frees its ordinal.
    let dropped = live(cursor.begin_effect_step(journal));
    cursor.cancel_live_effect(dropped);

    let effect = live(cursor.begin_effect_step(journal));
    assert!(effect.journaled());
    assert_eq!(cursor.begin_effect_step(journal), Ok(EffectStep::Nested));
    assert_eq!(
        cursor.run_or_replay_effect(&key, epoch, journal, &store, || Ok(vec![1])),
        Ok(vec![1]),
        "a nested effect runs as part of the outer one"
    );
    cursor.exit_effect_callback(); // Nested.
    cursor.exit_effect_callback(); // Outermost.
    assert!(
        cursor.begin_effect_step(journal).is_err(),
        "an effect cannot start while another is being written"
    );
    assert!(
        cursor
            .finish_turn(&key, epoch, journal, &store, &[])
            .is_err()
    );
    assert!(
        cursor
            .abort_turn(&key, epoch, journal, &store, None)
            .is_err()
    );
    let completion = effect.completion(&[7]).unwrap();
    assert!(matches!(
        &completion,
        JournalRecord::EffectCompletion { effect_idx: 0, .. }
    ));
    store
        .append_journal(&key, epoch.0, std::slice::from_ref(&completion))
        .unwrap();
    cursor.finish_live_effect(effect).unwrap();

    // A callback that unwinds leaves the turn able to abort or go on.
    let unwound = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        cursor.run_or_replay_effect(&key, epoch, journal, &store, || panic!("callback"))
    }));
    assert!(unwound.is_err());

    // The caller is gone while the second effect's append runs.
    let effect = live(cursor.begin_effect_step(journal));
    cursor.exit_effect_callback();
    let abandoned = effect.completion(&[8]).unwrap();
    store
        .append_journal(&key, epoch.0, std::slice::from_ref(&abandoned))
        .unwrap();
    cursor.poison_abandoned_write(effect);
    assert!(cursor.begin_effect_step(journal).is_err());
    assert!(cursor.begin_live_turn(true).is_err());
    assert!(cursor.begin_next_replay_turn().is_err());
    assert_eq!(cursor.last_turn_seq(), seq);
    assert!(
        cursor
            .finish_turn(&key, epoch, journal, &store, &[])
            .is_err()
    );
    assert!(
        cursor
            .abort_turn(&key, epoch, journal, &store, None)
            .is_err()
    );

    // The next activation replays both stored effects and resumes live after them.
    let loaded = store.fence_bump_and_load(&key, 0).unwrap();
    assert_eq!(loaded.journal, [turn_start(seq, 1), completion, abandoned]);
    let (mut cursor, _) = JournalReplayCursor::from_loaded(&loaded, 0).unwrap();
    cursor.begin_next_replay_turn().unwrap().unwrap();
    for stored in [7, 8] {
        assert_eq!(
            cursor.begin_effect_step(journal),
            Ok(EffectStep::Replayed(vec![stored]))
        );
    }
    let resumed = live(cursor.begin_effect_step(journal));
    assert!(matches!(
        resumed.completion(&[]),
        Some(JournalRecord::EffectCompletion { effect_idx: 2, .. })
    ));
}

#[test]
fn stored_reminder_acks_match_one_occurrence_on_both_stores() {
    let dir = TempDirGuard::new("reminder_cas");
    let key = GrainKey::from_static("reminder", b"cas");
    let id = ReminderId(1);
    let mem = InMemoryGrainStore::new();
    let wal = FsWalGrainStore::open(&dir.0).unwrap();
    for store in [&mem as &dyn GrainStorageAdapter, &wal] {
        store.fence_bump_and_load(&key, 0).unwrap();
        let reminder = ReminderRecord {
            reminder_id: id,
            name: "repeat".into(),
            schedule: ReminderSchedule::Repeating {
                next_due_epoch_ms: 10,
                interval_ms: 10,
            },
            payload: Vec::new(),
        };
        store.put_reminder(&key, 1, &reminder).unwrap();
        let ack = |expected, next| store.ack_or_advance_reminder(&key, 1, id, expected, next);
        assert_eq!(ack(10, Some(20)), Ok(true));
        assert_eq!(ack(10, Some(20)), Ok(false), "a late ack of occurrence 10");
        assert_eq!(ack(10, None), Ok(false), "a late delete of occurrence 10");
        assert_eq!(ack(30, Some(40)), Ok(false), "an occurrence not yet due");
        let stored = store.list_shard_reminders(0, 1).unwrap();
        assert_eq!(stored[0].1.schedule.next_due_epoch_ms(), 20);

        assert!(matches!(
            store.cancel_reminder(&key, 2, id, None),
            Err(StorageError::StaleEpoch(_))
        ));
        assert_eq!(store.cancel_reminder(&key, 1, id, None), Ok(true));
        assert_eq!(store.cancel_reminder(&key, 1, id, None), Ok(false));
        assert_eq!(ack(20, None), Ok(false));
    }
    drop(wal);
    let wal = FsWalGrainStore::open(&dir.0).expect("reopen");
    assert!(wal.list_shard_reminders(0, 1).unwrap().is_empty());
}

#[test]
fn reminder_leases_reject_late_deliveries_and_retries() {
    let store = InMemoryGrainStore::new();
    let key = GrainKey::from_static("reminder", b"lease");
    let id = ReminderId(1);
    let missing = Err(GrainError::ReminderNotFound(id));
    let epoch = GrainEpoch(store.fence_bump_and_load(&key, 0).unwrap().epoch);
    let reminder = ReminderRecord {
        reminder_id: id,
        name: "repeat".into(),
        schedule: ReminderSchedule::Repeating {
            next_due_epoch_ms: 10,
            interval_ms: 10,
        },
        payload: Vec::new(),
    };
    let stored_due = || {
        let stored = store.list_shard_reminders(0, 1).unwrap();
        stored.first().map(|(_, r)| r.schedule.next_due_epoch_ms())
    };
    let mut scheduler = ReminderScheduler::new();
    scheduler
        .register_and_persist(&store, key.clone(), epoch, reminder.clone())
        .unwrap();

    // A retry retires the failed dispatch at once and again when it is dispatched anew.
    let failed = scheduler.poll_due(10).0[0].lease;
    scheduler.retry_dispatch(id, failed);
    assert_eq!(
        scheduler.ack_delivery(&store, &key, epoch, id, failed),
        missing
    );
    let first = scheduler.poll_due(10).0[0].lease;
    assert_eq!(first.due_epoch_ms, failed.due_epoch_ms);
    assert!(first.dispatch_gen > failed.dispatch_gen);
    assert_eq!(
        scheduler.ack_delivery(&store, &key, epoch, id, failed),
        missing
    );
    scheduler.retry_dispatch(id, failed);
    assert!(
        scheduler.poll_due(10).0.is_empty(),
        "a stale retry rearmed it"
    );
    assert_eq!(stored_due(), Some(10));

    // A claimed acknowledgement is not interrupted by a retry or claimed twice.
    let prepared = scheduler.prepare_ack(&key, epoch, id, first).unwrap();
    scheduler.retry_dispatch(id, first);
    assert!(scheduler.poll_due(10).0.is_empty());
    assert_eq!(
        scheduler.ack_delivery(&store, &key, epoch, id, first),
        missing
    );
    let written = prepared.write(&store);
    assert_eq!(scheduler.commit_ack(prepared, written), Ok(()));
    assert_eq!(stored_due(), Some(20));

    // A late delivery of occurrence 10 leaves the dispatched occurrence 20 alone.
    let second = scheduler.poll_due(20).0[0].lease;
    assert_eq!(
        scheduler.ack_delivery(&store, &key, epoch, id, first),
        missing
    );
    assert_eq!(stored_due(), Some(20));

    // The grain registers the reminder again, at 100, between the claim and its write.
    let prepared = scheduler.prepare_ack(&key, epoch, id, second).unwrap();
    let moved = ReminderRecord {
        schedule: ReminderSchedule::OneShot { due_epoch_ms: 100 },
        ..reminder
    };
    scheduler
        .register_and_persist(&store, key.clone(), epoch, moved)
        .unwrap();
    let written = store.ack_or_advance_reminder(&key, epoch.0, id, 20, Some(30));
    assert_eq!(written, Ok(false));
    assert_eq!(scheduler.commit_ack(prepared, written), missing);
    assert_eq!(scheduler.peek_next_due_ms(), Some(100));
    assert_eq!(stored_due(), Some(100));

    // And cancels it between the next claim and its write.
    let third = scheduler.poll_due(100).0[0].lease;
    let prepared = scheduler.prepare_ack(&key, epoch, id, third).unwrap();
    assert_eq!(scheduler.cancel(&store, &key, epoch, id), Ok(true));
    let written = prepared.write(&store);
    assert_eq!(written, Ok(false));
    assert_eq!(scheduler.commit_ack(prepared, written), missing);
    assert_eq!((scheduler.active_count(), stored_due()), (0, None));
}

/// A wake schedules its stored reminders again under its own epoch, so the delivery that
/// caused the wake is acknowledged by a newer epoch than it was dispatched under.
#[test]
fn reminder_lease_survives_rescheduling_by_the_activation_it_woke() {
    let store = InMemoryGrainStore::new();
    let key = GrainKey::from_static("reminder", b"wake");
    let id = ReminderId(1);
    store.fence_bump_and_load(&key, 0).unwrap();
    let reminder = ReminderRecord {
        reminder_id: id,
        name: "once".into(),
        schedule: ReminderSchedule::OneShot { due_epoch_ms: 10 },
        payload: Vec::new(),
    };
    store.put_reminder(&key, 1, &reminder).unwrap();
    let mut scheduler = ReminderScheduler::new();
    scheduler.schedule_local(key.clone(), GrainEpoch(1), reminder.clone());
    let lease = scheduler.poll_due(10).0[0].lease;
    let woken = GrainEpoch(store.fence_bump_and_load(&key, 0).unwrap().epoch);
    scheduler.schedule_local(key.clone(), woken, reminder.clone());

    // Fenced while its claim was being written, that activation leaves the reminder to the
    // next one, which scheduled it meanwhile.
    let prepared = scheduler.prepare_ack(&key, woken, id, lease).unwrap();
    let next = GrainEpoch(store.fence_bump_and_load(&key, 0).unwrap().epoch);
    scheduler.schedule_local(key.clone(), next, reminder);
    let written = prepared.write(&store);
    assert!(matches!(
        scheduler.commit_ack(prepared, written),
        Err(GrainError::StaleEpoch(_))
    ));
    let (woken, lease) = (next, scheduler.poll_due(10).0[0].lease);
    assert_eq!(
        scheduler.ack_delivery(&store, &key, woken, id, lease),
        Ok(())
    );
    assert_eq!(scheduler.active_count(), 0);
}

#[test]
fn activation_runs_storage_and_allocation_with_the_directory_unlocked() {
    let arbiter = ArbiterShard::new(
        1,
        Arc::new(GrainDirectory::new()),
        Arc::new(QuorumLease::single_node(0)),
        Arc::new(ActivationSemaphore::new(4)),
    );
    let store = InMemoryGrainStore::new();
    let opts = GrainOptions::single().durability(DurabilityMode::None);
    let key = GrainKey::from_static("unlocked", b"a");
    let adopted = GrainResidence {
        pid: RawWord::pid(9, 0),
        node_slot: 3,
        creation: 1,
        epoch: GrainEpoch(u64::MAX),
        schema: 1,
    };
    let result = arbiter
        .locate_or_activate(&key, opts, &store, 0, |_| {
            // Both calls take the key's own stripe.
            assert_eq!(arbiter.directory().lookup(&key), None);
            arbiter.adopt_from_probe(key.clone(), adopted);
            (RawWord::pid(1, 0), 0, 1)
        })
        .unwrap();
    assert!(result.was_existing && result.loaded.is_none());
    assert_eq!(result.residence, adopted, "a newer adopted residence wins");

    // An allocator that unwinds releases the key for the next activation.
    arbiter.directory().invalidate(&key);
    let unwound = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        arbiter.locate_or_activate(&key, opts, &store, 0, |_| panic!("allocator"))
    }));
    assert!(unwound.is_err());
    let retried = arbiter
        .locate_or_activate(&key, opts, &store, 0, |_| (RawWord::pid(2, 0), 0, 1))
        .unwrap();
    assert!(!retried.was_existing);
}

#[test]
fn arbiter_shards_share_one_coherent_cluster_view() {
    let view = Arc::new(RwLock::new(Arc::new(PublishedClusterView::new(
        Arc::new("ring 5"),
        5,
    ))));
    let shard = || {
        ArbiterShard::with_cluster_view(
            Arc::clone(&view),
            Arc::new(GrainDirectory::new()),
            Arc::new(QuorumLease::single_node(0)),
            Arc::new(ActivationSemaphore::new(1)),
        )
    };
    let (publisher, reader) = (shard(), shard());
    let held = reader.cluster_view();
    assert_eq!(reader.mint_min_epoch(), Ok(GrainEpoch::volatile(5, 1)));

    assert!(publisher.publish_cluster_view(Arc::new("ring 7"), 7));
    assert!(!publisher.publish_cluster_view(Arc::new("ring 6"), 6));
    let seen = reader.cluster_view();
    assert_eq!((*seen.ring, seen.ring_view_epoch), ("ring 7", 7));
    assert_eq!(seen.volatile_epoch_base, GrainEpoch::volatile(7, 0));
    assert_eq!(reader.mint_min_epoch(), Ok(GrainEpoch::volatile(7, 1)));
    assert_eq!((*held.ring, held.ring_view_epoch), ("ring 5", 5));
}

/// How [`LostReplyStore`] loses the result of a write it stored.
#[derive(Clone, Copy)]
enum LostReply {
    Io,
    Unwind,
}

/// An in-memory store that can apply its next journal append or reminder acknowledgement
/// and then lose the result.
#[derive(Default)]
struct LostReplyStore {
    inner: InMemoryGrainStore,
    lose_next: Mutex<Option<LostReply>>,
}

impl LostReplyStore {
    fn lose_next(&self, how: LostReply) {
        *self.lose_next.lock().unwrap() = Some(how);
    }

    fn reply<T>(&self, stored: Result<T, StorageError>) -> Result<T, StorageError> {
        let lost = self.lose_next.lock().unwrap().take();
        match lost {
            None => stored,
            Some(LostReply::Io) => Err(StorageError::Io("reply lost".into())),
            Some(LostReply::Unwind) => panic!("adapter"),
        }
    }
}

impl GrainStorageAdapter for LostReplyStore {
    fn store_id(&self) -> StoreId {
        self.inner.store_id()
    }
    fn current_epoch(&self, key: &GrainKey) -> Result<u64, StorageError> {
        GrainStorageAdapter::current_epoch(&self.inner, key)
    }

    fn claim_fence(&self, key: &GrainKey, epoch: u64) -> Result<(), StorageError> {
        self.inner.claim_fence(key, epoch)
    }

    fn fence_bump_and_load(
        &self,
        key: &GrainKey,
        min_next_epoch: u64,
    ) -> Result<LoadedGrainRecord, StorageError> {
        self.inner.fence_bump_and_load(key, min_next_epoch)
    }
    fn append_journal(
        &self,
        key: &GrainKey,
        epoch: u64,
        records: &[JournalRecord],
    ) -> Result<(), StorageError> {
        let stored = self.inner.append_journal(key, epoch, records);
        if records.is_empty() {
            return stored; // A fence check.
        }
        self.reply(stored)
    }
    fn put_reminder(
        &self,
        key: &GrainKey,
        epoch: u64,
        reminder: &ReminderRecord,
    ) -> Result<(), StorageError> {
        self.inner.put_reminder(key, epoch, reminder)
    }
    fn ack_or_advance_reminder(
        &self,
        key: &GrainKey,
        epoch: u64,
        id: ReminderId,
        expected_due_epoch_ms: u64,
        next_due_ms: Option<u64>,
    ) -> Result<bool, StorageError> {
        self.reply(self.inner.ack_or_advance_reminder(
            key,
            epoch,
            id,
            expected_due_epoch_ms,
            next_due_ms,
        ))
    }
    fn list_shard_reminders(
        &self,
        shard_idx: usize,
        shard_count: usize,
    ) -> Result<Vec<(GrainKey, ReminderRecord)>, StorageError> {
        self.inner.list_shard_reminders(shard_idx, shard_count)
    }

    fn fence_bump_and_load_if_rewrite_needed(
        &self,
        _: &GrainKey,
        _: u32,
        _: u64,
    ) -> Result<RewriteLoadOutcome, StorageError> {
        unimplemented!()
    }
    fn fence_bump_and_snapshot_if_epoch(
        &self,
        _: &GrainKey,
        _: u64,
        _: u64,
        _: u64,
        _: &SnapshotRecord,
    ) -> Result<(), StorageError> {
        unimplemented!()
    }
    fn put_snapshot(
        &self,
        _: &GrainKey,
        _: u64,
        _: &SnapshotRecord,
        _: u64,
    ) -> Result<(), StorageError> {
        unimplemented!()
    }
    fn replace_snapshot_and_journal(
        &self,
        _: &GrainKey,
        _: u64,
        _: Option<&SnapshotRecord>,
        _: &[JournalRecord],
    ) -> Result<(), StorageError> {
        unimplemented!()
    }
    fn cancel_reminder(
        &self,
        _: &GrainKey,
        _: u64,
        _: ReminderId,
        _: Option<&CancelReceipt<'_>>,
    ) -> Result<bool, StorageError> {
        unimplemented!()
    }
    fn put_branch(&self, _: &GrainKey, _: &BranchRecord) -> Result<(), StorageError> {
        unimplemented!()
    }
    fn list_branches(&self, _: &GrainKey) -> Result<Vec<BranchRecord>, StorageError> {
        unimplemented!()
    }
    fn merge_branches(
        &self,
        _: &GrainKey,
        _: u64,
        _: Option<(&SnapshotRecord, u64)>,
        _: &[BranchRecord],
    ) -> Result<(), StorageError> {
        unimplemented!()
    }
    fn has_state(&self, _: &GrainKey) -> Result<bool, StorageError> {
        unimplemented!()
    }
    fn purge_grain(&self, _: &GrainKey) -> Result<bool, StorageError> {
        unimplemented!()
    }
    fn list_keys_by_type(&self, _: &Atom, _: u64, _: usize) -> Result<ListKeysPage, StorageError> {
        unimplemented!()
    }
}

/// A completion stored without a reply is never followed by a second run of its callback:
/// the cursor refuses everything, and the next activation replays the stored result.
#[test]
fn lost_effect_completion_reply_poisons_the_cursor() {
    let journal = DurabilityMode::Journal;
    for how in [LostReply::Io, LostReply::Unwind] {
        let store = LostReplyStore::default();
        let key = GrainKey::from_static("effects", b"lost");
        let loaded = store.fence_bump_and_load(&key, 0).unwrap();
        let epoch = GrainEpoch(loaded.epoch);
        let (mut cursor, _) = JournalReplayCursor::from_loaded(&loaded, 0).unwrap();
        let seq = cursor.begin_live_turn(true).unwrap();
        store
            .append_journal(&key, epoch.0, &[turn_start(seq, 1)])
            .unwrap();

        store.lose_next(how);
        let lost = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            cursor.run_or_replay_effect(&key, epoch, journal, &store, || Ok(vec![7]))
        }));
        match how {
            LostReply::Io => assert_eq!(
                lost.unwrap(),
                Err(GrainError::Storage(StorageError::Io("reply lost".into())))
            ),
            LostReply::Unwind => assert!(lost.is_err()),
        }
        let retried = cursor.run_or_replay_effect(&key, epoch, journal, &store, || {
            panic!("the callback ran again")
        });
        assert!(retried.is_err());
        assert!(
            cursor
                .finish_turn(&key, epoch, journal, &store, &[])
                .is_err()
        );
        assert!(
            cursor
                .abort_turn(&key, epoch, journal, &store, None)
                .is_err()
        );
        assert!(cursor.begin_live_turn(true).is_err());

        let loaded = store.fence_bump_and_load(&key, 0).unwrap();
        let epoch = GrainEpoch(loaded.epoch);
        let (mut cursor, _) = JournalReplayCursor::from_loaded(&loaded, 0).unwrap();
        cursor.begin_next_replay_turn().unwrap().unwrap();
        assert_eq!(
            cursor.run_or_replay_effect(&key, epoch, journal, &store, || {
                panic!("the stored effect ran again")
            }),
            Ok(vec![7])
        );
        assert_eq!(
            cursor.finish_turn(&key, epoch, journal, &store, &[]),
            Ok(seq)
        );
    }
}

/// A completion the store refused because the activation is fenced was not written, so the
/// turn still ends with the fence error.
#[test]
fn fenced_effect_completion_keeps_the_fence_error() {
    let store = InMemoryGrainStore::new();
    let key = GrainKey::from_static("effects", b"fenced");
    let journal = DurabilityMode::Journal;
    let loaded = store.fence_bump_and_load(&key, 0).unwrap();
    let epoch = GrainEpoch(loaded.epoch);
    let (mut cursor, _) = JournalReplayCursor::from_loaded(&loaded, 0).unwrap();
    cursor.begin_live_turn(true).unwrap();
    let fenced = cursor.run_or_replay_effect(&key, epoch, journal, &store, || {
        store.fence_bump_and_load(&key, 0).unwrap();
        Ok(vec![7])
    });
    assert!(matches!(fenced, Err(GrainError::StaleEpoch(_))));
    assert!(matches!(
        cursor.abort_turn(&key, epoch, journal, &store, None),
        Err(GrainError::StaleEpoch(_))
    ));
}

#[test]
fn turns_cannot_start_while_an_effect_is_outstanding() {
    let journal = DurabilityMode::Journal;
    let loaded = LoadedGrainRecord {
        epoch: 1,
        snapshot: None,
        journal: vec![turn_start(1, 1), turn_commit(1), turn_start(2, 1)],
        reminders: Vec::new(),
    };
    let assert_refused = |cursor: &mut JournalReplayCursor| {
        assert!(cursor.begin_live_turn(true).is_err());
        assert!(cursor.begin_next_replay_turn().is_err());
        assert_eq!(cursor.last_turn_seq(), 3);
        assert_eq!(cursor.active_turn_seq(), Some(3));
        let queued: Vec<u64> = cursor.pending_turns().map(|turn| turn.turn_seq).collect();
        assert_eq!(queued, [1, 2]);
    };
    for poison in [false, true] {
        let (mut cursor, _) = JournalReplayCursor::from_loaded(&loaded, 0).unwrap();
        // A live turn with replay turns still queued, so both starts have something to lose.
        assert_eq!(cursor.begin_live_turn(true), Ok(3));
        let Ok(EffectStep::Live(effect)) = cursor.begin_effect_step(journal) else {
            panic!("expected a live effect");
        };
        assert_refused(&mut cursor); // In its callback.
        cursor.exit_effect_callback();
        assert_refused(&mut cursor); // Being written.
        if poison {
            cursor.poison_abandoned_write(effect);
            assert_refused(&mut cursor);
        } else {
            cursor.finish_live_effect(effect).unwrap();
            let replayed = cursor.begin_next_replay_turn().unwrap().unwrap();
            assert_eq!(replayed.turn_seq, 1);
            assert_eq!(cursor.begin_live_turn(true), Ok(4));
        }
    }
}

/// A claim that is dropped, or whose write unwinds, is retried as an acknowledgement: the
/// occurrence is never dispatched to its handler again.
#[test]
fn abandoned_reminder_acks_are_retried_without_redelivery() {
    let key = GrainKey::from_static("reminder", b"abandoned");
    let id = ReminderId(1);
    let store = LostReplyStore::default();
    let epoch = GrainEpoch(store.fence_bump_and_load(&key, 0).unwrap().epoch);
    let reminder = ReminderRecord {
        reminder_id: id,
        name: "repeat".into(),
        schedule: ReminderSchedule::Repeating {
            next_due_epoch_ms: 10,
            interval_ms: 10,
        },
        payload: Vec::new(),
    };
    let stored_due = || {
        let stored = store.list_shard_reminders(0, 1).unwrap();
        stored.first().map(|(_, r)| r.schedule.next_due_epoch_ms())
    };
    let mut scheduler = ReminderScheduler::new();
    scheduler
        .register_and_persist(&store, key.clone(), epoch, reminder.clone())
        .unwrap();
    let retry = |scheduler: &mut ReminderScheduler, due_ms| {
        assert_eq!(scheduler.peek_next_due_ms(), Some(due_ms));
        let (due, acks) = scheduler.poll_due(due_ms);
        assert!(due.is_empty(), "the handler would run again");
        assert_eq!(acks.len(), 1);
        acks[0].lease
    };

    // Dropped before its write, and rescheduled unchanged meanwhile.
    let lease = scheduler.poll_due(10).0[0].lease;
    let claim = scheduler.prepare_ack(&key, epoch, id, lease).unwrap();
    assert_eq!(scheduler.peek_next_due_ms(), None);
    drop(claim);
    scheduler.schedule_local(key.clone(), epoch, reminder.clone());
    scheduler.retry_dispatch(id, lease);
    let lease = retry(&mut scheduler, 10);
    assert_eq!(stored_due(), Some(10));
    assert_eq!(
        scheduler.ack_delivery(&store, &key, epoch, id, lease),
        Ok(())
    );
    assert_eq!(stored_due(), Some(20));

    // The adapter unwinds after advancing the reminder; the retry confirms the advance.
    let lease = scheduler.poll_due(20).0[0].lease;
    store.lose_next(LostReply::Unwind);
    let unwound = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        scheduler.ack_delivery(&store, &key, epoch, id, lease)
    }));
    assert!(unwound.is_err());
    assert_eq!(stored_due(), Some(30));
    let lease = retry(&mut scheduler, 20);
    assert_eq!(
        scheduler.ack_delivery(&store, &key, epoch, id, lease),
        Ok(())
    );
    assert_eq!(stored_due(), Some(30));
    assert_eq!(scheduler.peek_next_due_ms(), Some(30));

    // A claim abandoned after its reminder was replaced leaves the replacement alone.
    let lease = scheduler.poll_due(30).0[0].lease;
    let claim = scheduler.prepare_ack(&key, epoch, id, lease).unwrap();
    let moved = ReminderRecord {
        schedule: ReminderSchedule::OneShot { due_epoch_ms: 100 },
        ..reminder
    };
    scheduler
        .register_and_persist(&store, key.clone(), epoch, moved)
        .unwrap();
    drop(claim);
    assert_eq!(scheduler.peek_next_due_ms(), Some(100));
    let (due, acks) = scheduler.poll_due(100);
    assert_eq!((due.len(), acks.len()), (1, 0));

    // A one-shot deleted by an unwinding write is dropped once its retry finds it gone.
    store.lose_next(LostReply::Unwind);
    let unwound = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        scheduler.ack_delivery(&store, &key, epoch, id, due[0].lease)
    }));
    assert!(unwound.is_err());
    let lease = retry(&mut scheduler, 100);
    assert_eq!(
        scheduler.ack_delivery(&store, &key, epoch, id, lease),
        Err(GrainError::ReminderNotFound(id))
    );
    assert_eq!(scheduler.active_count(), 0);
}

/// While one key is being provisioned, a second caller for it waits without a permit, so an
/// unrelated key gets every permit that is left.
#[test]
fn same_key_followers_take_no_activation_permit() {
    for limit in [1, 2] {
        let arbiter = ArbiterShard::new(
            1,
            Arc::new(GrainDirectory::new()),
            Arc::new(QuorumLease::single_node(0)),
            Arc::new(ActivationSemaphore::new(limit)),
        );
        let store = InMemoryGrainStore::new();
        let opts = GrainOptions::single().durability(DurabilityMode::None);
        let key = GrainKey::from_static("permits", b"held");
        let unrelated = GrainKey::from_static("permits", b"unrelated");
        let (holding, held) = std::sync::mpsc::channel();
        let (release, released) = std::sync::mpsc::channel::<()>();
        std::thread::scope(|scope| {
            let (arbiter, store, key) = (&arbiter, &store, &key);
            let first = scope.spawn(move || {
                arbiter.locate_or_activate(key, opts, store, 0, |_| {
                    holding.send(()).unwrap();
                    released.recv().unwrap();
                    (RawWord::pid(1, 0), 0, 1)
                })
            });
            held.recv().unwrap();
            let follower = scope.spawn(move || {
                arbiter.locate_or_activate(key, opts, store, 0, |_| panic!("activated twice"))
            });
            // Time for the follower to reach its wait, or to be refused.
            std::thread::sleep(Duration::from_millis(50));
            let refused = follower.is_finished();
            let in_flight = arbiter.semaphore().in_flight();
            let other = arbiter
                .locate_or_activate(&unrelated, opts, store, 0, |_| (RawWord::pid(2, 0), 0, 1));
            release.send(()).unwrap();

            let first = first.join().unwrap().unwrap();
            let follower = follower.join().unwrap().expect("the follower waits");
            assert!(!refused);
            assert_eq!(in_flight, 1, "only the provisioning caller holds a permit");
            assert!(!first.was_existing && follower.was_existing);
            assert_eq!(follower.residence, first.residence);
            match limit {
                1 => assert_eq!(other.unwrap_err(), GrainError::ActivationQueueFull),
                _ => assert!(!other.unwrap().was_existing),
            }
        });
        assert_eq!(arbiter.semaphore().in_flight(), 0);
    }
}

/// A fence claim raises the fence to its epoch, never past it, and a lower epoch is refused.
#[test]
fn a_fence_claim_never_passes_a_newer_fence() {
    let key = GrainKey::from_static("claims", b"k");
    let check = |store: &dyn GrainStorageAdapter| {
        store.claim_fence(&key, 5).expect("first claim");
        store.claim_fence(&key, 5).expect("the same claim again");
        for stale in [0, 4] {
            let refused = store.claim_fence(&key, stale);
            assert!(
                matches!(refused, Err(StorageError::StaleEpoch(e)) if e.current_epoch == 5),
                "{refused:?}"
            );
        }
        assert_eq!(store.current_epoch(&key), Ok(5));
    };
    check(&InMemoryGrainStore::new());

    let dir = TempDirGuard::new("fence_claim");
    check(&FsWalGrainStore::open(&dir.0).expect("open"));
    let reopened = FsWalGrainStore::open(&dir.0).expect("reopen");
    assert_eq!(reopened.current_epoch(&key), Ok(5));
    assert!(reopened.claim_fence(&key, 4).is_err());
}

/// A cancellation and its journal receipt are one write: a refused receipt keeps the
/// reminder, and both survive a reopen.
#[test]
fn a_cancellation_writes_its_receipt_with_it() {
    let key = GrainKey::from_static("receipts", b"k");
    let dir = TempDirGuard::new("cancel_receipt");
    let receipt = |effect_idx: u32| {
        move |removed: bool| JournalRecord::EffectCompletion {
            turn_seq: 1,
            effect_idx,
            result_bytes: vec![u8::from(removed)],
        }
    };
    let start = JournalRecord::TurnStart {
        turn_seq: 1,
        schema: 1,
        request_id: None,
        kind: JournalTurnKind::Call,
        payload: Vec::new(),
    };
    let expected = [start.clone(), receipt(0)(true), receipt(1)(false)];
    let check = |store: &dyn GrainStorageAdapter| {
        let epoch = store.fence_bump_and_load(&key, 1).unwrap().epoch;
        let reminder = ReminderRecord {
            reminder_id: ReminderId(1),
            name: "r".into(),
            schedule: ReminderSchedule::OneShot { due_epoch_ms: 10 },
            payload: Vec::new(),
        };
        store.put_reminder(&key, epoch, &reminder).unwrap();
        store
            .append_journal(&key, epoch, core::slice::from_ref(&start))
            .unwrap();
        let cancel = |epoch, receipt: &CancelReceipt<'_>| {
            store.cancel_reminder(&key, epoch, ReminderId(1), Some(receipt))
        };
        let fenced = cancel(epoch + 1, &receipt(0));
        assert!(
            matches!(fenced, Err(StorageError::StaleEpoch(_))),
            "{fenced:?}"
        );
        let misplaced = cancel(epoch, &|_| start.clone());
        assert!(
            matches!(misplaced, Err(StorageError::NonMonotonicJournal { .. })),
            "{misplaced:?}"
        );
        assert_eq!(store.list_shard_reminders(0, 1).unwrap().len(), 1);
        assert_eq!(cancel(epoch, &receipt(0)), Ok(true));
        assert_eq!(cancel(epoch, &receipt(1)), Ok(false));
        let loaded = store.fence_bump_and_load(&key, 1).unwrap();
        assert_eq!(loaded.journal, expected);
        assert!(loaded.reminders.is_empty());
    };
    check(&InMemoryGrainStore::new());
    check(&FsWalGrainStore::open(&dir.0).expect("open"));
    let reopened = FsWalGrainStore::open(&dir.0).expect("reopen");
    let loaded = reopened.fence_bump_and_load(&key, 1).unwrap();
    assert_eq!(loaded.journal, expected);
    assert!(loaded.reminders.is_empty());
}

/// Every activation without durability takes the store's next fence, so two hosts that share
/// a store never share an epoch, and the replaced one cannot write even its first reminder.
#[test]
fn a_volatile_activation_fences_the_one_it_replaces() {
    let key = GrainKey::from_static("volatile", b"k");
    let store = InMemoryGrainStore::new();
    let activate = || {
        let arbiter = ArbiterShard::new(
            1,
            Arc::new(GrainDirectory::new()),
            Arc::new(QuorumLease::single_node(0)),
            Arc::new(ActivationSemaphore::new(1)),
        );
        let options = GrainOptions::single().durability(DurabilityMode::None);
        arbiter
            .locate_or_activate(&key, options, &store, 0, |_| {
                (RawWord::local_pid(0, 1, 1), 0, 1)
            })
            .expect("activate")
            .residence
            .epoch
            .as_u64()
    };
    let first = activate();
    assert_eq!(store.current_epoch(&key), first);
    let second = activate();
    assert!(second > first);
    assert!(store.claim_fence(&key, first).is_err(), "superseded");
    store.claim_fence(&key, second).expect("current");
}
