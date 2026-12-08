//! Epoch-fenced storage contract (`GrainStorageAdapter`) and record schemas.

use core::cmp::Reverse;
use core::ops::Bound;
use std::collections::{BTreeMap, BTreeSet, BinaryHeap};

use erly_symbols::Atom;

use super::dedup::DedupEntry;
use super::types::{BranchId, GrainKey, ReminderId, RequestId, StaleEpoch, StorageError};

/// Encoding tag for a [`SnapshotRecord`]'s payload bytes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u8)]
pub enum SnapshotPayloadKind {
    /// Portable ETF bytes.
    #[default]
    PortableEtf = 0,
    /// `DREAM_GRAIN_SNAP_V1` dual-lane (`[RawWord]` fast lane + ETF fallback).
    FastLaneAndEtf = 1,
    /// Opaque serialized Rust or application bytes.
    OpaqueBytes = 2,
}

impl SnapshotPayloadKind {
    pub fn from_u8(tag: u8) -> Result<Self, StorageError> {
        match tag {
            0 => Ok(Self::PortableEtf),
            1 => Ok(Self::FastLaneAndEtf),
            2 => Ok(Self::OpaqueBytes),
            other => Err(StorageError::CorruptData(format!(
                "unknown snapshot payload kind tag {other}"
            ))),
        }
    }
}

/// Fenced snapshot record embedding the bounded `RequestId` deduplication ring.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SnapshotRecord {
    pub epoch: u64,
    pub last_turn_seq: u64,
    pub schema: u32,
    pub payload_kind: SnapshotPayloadKind,
    pub bytes: Vec<u8>,
    pub dedup_entries: Vec<DedupEntry>,
}

/// Kind of journaled turn envelope.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum JournalTurnKind {
    Call = 0,
    Cast = 1,
    Reminder = 2,
}

impl JournalTurnKind {
    pub fn from_u8(tag: u8) -> Result<Self, StorageError> {
        match tag {
            0 => Ok(Self::Call),
            1 => Ok(Self::Cast),
            2 => Ok(Self::Reminder),
            other => Err(StorageError::CorruptData(format!(
                "unknown journal turn kind tag {other}"
            ))),
        }
    }
}

/// The `effect_idx` of a turn's effect at position `idx`. The two highest ordinals are
/// reserved so an effect's [`JournalRecord::step_order`] never reaches the commit position.
///
/// # Errors
///
/// Returns [`StorageError::CorruptData`] when `idx` has no free ordinal.
pub fn checked_effect_ordinal<I: TryInto<u32>>(idx: I) -> Result<u32, StorageError> {
    idx.try_into()
        .ok()
        .filter(|&ordinal| ordinal < u32::MAX - 1)
        .ok_or_else(|| StorageError::CorruptData("journal effect ordinal exhausted".into()))
}

/// Durable journal record appended inside an epoch-fenced activation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum JournalRecord {
    /// Inbound turn envelope written before executing the handler.
    TurnStart {
        turn_seq: u64,
        schema: u32,
        request_id: Option<RequestId>,
        kind: JournalTurnKind,
        payload: Vec<u8>,
    },
    /// Deterministic external side-effect completion (`call_grain`, `effect`, `persist`,
    /// `schedule_reminder`, `now_ms`) recorded so crash replay never re-executes it.
    EffectCompletion {
        turn_seq: u64,
        effect_idx: u32,
        result_bytes: Vec<u8>,
    },
    /// Final turn commit marker with serialized reply bytes.
    TurnCommit { turn_seq: u64, reply_bytes: Vec<u8> },
    /// Final marker of a turn whose handler failed. Replay skips the turn, so its state
    /// changes never return; a retry of its request gets `reply_bytes` when it has one.
    TurnAbort {
        turn_seq: u64,
        reply_bytes: Option<Vec<u8>>,
    },
}

impl JournalRecord {
    /// Sequence number of the turn owning this record.
    #[must_use]
    pub const fn turn_seq(&self) -> u64 {
        match *self {
            Self::TurnStart { turn_seq, .. }
            | Self::EffectCompletion { turn_seq, .. }
            | Self::TurnCommit { turn_seq, .. }
            | Self::TurnAbort { turn_seq, .. } => turn_seq,
        }
    }

    /// Monotonic within-turn ordering key: `0` for `TurnStart`, `effect_idx + 1` for
    /// `EffectCompletion`, `u32::MAX` for `TurnCommit` and `TurnAbort`. Storage reserves the
    /// two highest effect ordinals so they cannot overlap the commit position.
    #[must_use]
    pub const fn step_order(&self) -> u32 {
        match *self {
            Self::TurnStart { .. } => 0,
            Self::EffectCompletion { effect_idx, .. } => effect_idx.saturating_add(1),
            Self::TurnCommit { .. } | Self::TurnAbort { .. } => u32::MAX,
        }
    }
}

/// Schedule specification for a durable reminder.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReminderSchedule {
    OneShot {
        due_epoch_ms: u64,
    },
    Repeating {
        next_due_epoch_ms: u64,
        interval_ms: u64,
    },
}

impl ReminderSchedule {
    /// Next firing timestamp in epoch milliseconds.
    #[must_use]
    pub const fn next_due_epoch_ms(&self) -> u64 {
        match *self {
            Self::OneShot { due_epoch_ms } => due_epoch_ms,
            Self::Repeating {
                next_due_epoch_ms, ..
            } => next_due_epoch_ms,
        }
    }
}

/// Durable reminder persisted per unique [`ReminderId`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReminderRecord {
    pub reminder_id: ReminderId,
    pub name: String,
    pub schedule: ReminderSchedule,
    pub payload: Vec<u8>,
}

/// Provenance metadata recorded on a minority-partition branch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BranchMeta {
    pub branch_id: BranchId,
    pub created_epoch_ms: u64,
    pub node_name: String,
    pub creation: u32,
}

/// Isolated minority-partition branch state for `PartitionPolicy::Availability`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BranchRecord {
    pub branch_id: BranchId,
    /// Observed main-copy epoch when this branch was created. Storage rejects any
    /// `put_branch` whose `origin_epoch` is strictly older than the grain's `purged_epoch`,
    /// preventing pre-purge branches from resurrecting deleted state.
    pub origin_epoch: u64,
    pub schema: u32,
    pub snapshot: Option<SnapshotRecord>,
    pub journal_entries: Vec<JournalRecord>,
    pub meta: BranchMeta,
}

/// Result of [`GrainStorageAdapter::fence_bump_and_load`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LoadedGrainRecord {
    pub epoch: u64,
    pub snapshot: Option<SnapshotRecord>,
    pub journal: Vec<JournalRecord>,
    pub reminders: Vec<ReminderRecord>,
}

/// Result of [`GrainStorageAdapter::fence_bump_and_load_if_rewrite_needed`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RewriteLoadOutcome {
    /// Nothing is stored below the target schema. The fence did not move.
    UpToDate,
    /// A stored record has `found_schema`, newer than the target. The fence did not move.
    NewerSchema { found_schema: u32 },
    /// A stored record is older than the target: the fence advanced, and these are the
    /// records to rewrite under the new epoch.
    FencedForRewrite(LoadedGrainRecord),
}

/// Bounded page returned by [`GrainStorageAdapter::list_keys_by_type`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ListKeysPage {
    pub keys: Vec<GrainKey>,
    pub next_cursor: Option<u64>,
}

/// Names the stored records a [`GrainStorageAdapter`] reads and writes, so cluster nodes can
/// tell whether they share them.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum StoreId {
    /// Records a database or service keeps for every node that reaches it. The adapter
    /// creates a random 128-bit ID once, when it first initializes those records, and
    /// stores it with them, so every node and every restart reports the same ID.
    Shared(u128),
    /// Records only this process reaches, such as an in-memory store or a store directory
    /// this process holds open. Numbered in creation order; the host tells one process's
    /// numbers from another's.
    ProcessLocal(u64),
}

impl StoreId {
    /// The next process-local ID: two stores that hold it are the same store.
    #[must_use]
    pub fn process_local() -> Self {
        static NEXT: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(1);
        Self::ProcessLocal(NEXT.fetch_add(1, core::sync::atomic::Ordering::Relaxed))
    }
}

/// The journal record [`GrainStorageAdapter::cancel_reminder`] appends, given whether the
/// reminder was stored.
pub type CancelReceipt<'a> = dyn Fn(bool) -> JournalRecord + 'a;

/// Converts an owned or shared grain store for registration.
#[diagnostic::on_unimplemented(
    message = "`{Self}` is not a grain store",
    note = "pass a GrainStorageAdapter or an Arc containing one, such as InMemoryGrainStore::new()"
)]
pub trait IntoGrainStore {
    /// Share the adapter with the registered grain type.
    fn into_grain_store(self) -> std::sync::Arc<dyn GrainStorageAdapter>;
}

impl<S: GrainStorageAdapter> IntoGrainStore for S {
    fn into_grain_store(self) -> std::sync::Arc<dyn GrainStorageAdapter> {
        std::sync::Arc::new(self)
    }
}

impl<S: GrainStorageAdapter> IntoGrainStore for std::sync::Arc<S> {
    fn into_grain_store(self) -> std::sync::Arc<dyn GrainStorageAdapter> {
        self
    }
}

impl IntoGrainStore for std::sync::Arc<dyn GrainStorageAdapter> {
    fn into_grain_store(self) -> std::sync::Arc<dyn GrainStorageAdapter> {
        self
    }
}

/// Epoch-fenced storage contract backing durable grains, reminders, and availability branches.
pub trait GrainStorageAdapter: Send + Sync + 'static {
    /// The ID of the records this adapter reads and writes. Two adapters return the same ID
    /// exactly when they share those records, and an adapter returns the same ID after a
    /// restart. Cluster nodes compare it for every durable grain type they both host and
    /// refuse to activate a grain whose type another node stores elsewhere.
    ///
    /// An adapter over a database or service returns [`StoreId::Shared`] with a random ID it
    /// created once, when it first initialized its records, and persisted with them (for
    /// example as a row in its database). An adapter whose records only this process can
    /// reach returns a [`StoreId::process_local`] it took when it was created.
    fn store_id(&self) -> StoreId;

    /// Returns `true` when this adapter performs blocking disk or network I/O and must be
    /// offloaded off BEAM scheduler threads and Tokio async worker threads. Defaults to `true`
    /// for safety; purely in-memory adapters such as `InMemoryGrainStore` return `false`.
    fn is_blocking_io(&self) -> bool {
        true
    }

    /// Inspect the latest persisted `max_epoch` for `key` (`0` if never stored), without
    /// advancing the fence. It seeds [`BranchRecord::origin_epoch`] for purge fencing, and
    /// tells stateless workers and moved grains which epochs others wrote under.
    fn current_epoch(&self, key: &GrainKey) -> Result<u64, StorageError>;

    /// Atomically raise `max_epoch` to `epoch` unless it is there already, creating the
    /// record if `key` has none. A grain without durability claims its epoch before it
    /// starts on a node it moved to, and before it changes a reminder, since stateless
    /// workers start without writing a fence.
    ///
    /// # Errors
    ///
    /// Writes nothing and returns `StaleEpoch` when the fence is above `epoch`: a newer
    /// activation owns the grain.
    fn claim_fence(&self, key: &GrainKey, epoch: u64) -> Result<(), StorageError>;

    /// Atomically bump `max_epoch = max(max_epoch + 1, min_next_epoch)` and load the
    /// latest snapshot, trailing journal entries, and active reminders.
    /// Returns an error when the fence cannot advance.
    fn fence_bump_and_load(
        &self,
        key: &GrainKey,
        min_next_epoch: u64,
    ) -> Result<LoadedGrainRecord, StorageError>;

    /// Atomically check the stored schemas of `key` against `target_schema` and, only when
    /// one is older, advance the fence as [`Self::fence_bump_and_load`] does and load the
    /// records. The check covers the snapshot and every retained
    /// [`JournalRecord::TurnStart`], so a grain with only a journal is rewritten too. A
    /// newer schema takes precedence over an older one. An absent key is up to date and
    /// stays absent.
    ///
    /// # Errors
    ///
    /// Returns an error, leaving the fence in place, when the stored records cannot be read
    /// or the fence cannot advance.
    fn fence_bump_and_load_if_rewrite_needed(
        &self,
        key: &GrainKey,
        target_schema: u32,
        min_next_epoch: u64,
    ) -> Result<RewriteLoadOutcome, StorageError>;

    /// Atomically advance the fence from `expected_from_epoch` to `new_epoch`, store
    /// `snapshot`, and prune the journal through `prune_through`. A live handoff uses this
    /// so a crash leaves either the old owner's records or the new owner's, never a moved
    /// fence without its snapshot. `new_epoch` is `expected_from_epoch + 1`, and the
    /// snapshot carries `new_epoch`.
    ///
    /// # Errors
    ///
    /// Writes nothing and returns `StaleEpoch` if the fence is not at `expected_from_epoch`,
    /// or `CorruptData` if `new_epoch` or the snapshot's epoch is wrong, the snapshot
    /// sequence regresses, or `prune_through` exceeds `snapshot.last_turn_seq`.
    fn fence_bump_and_snapshot_if_epoch(
        &self,
        key: &GrainKey,
        expected_from_epoch: u64,
        new_epoch: u64,
        prune_through: u64,
        snapshot: &SnapshotRecord,
    ) -> Result<(), StorageError>;

    /// Atomically store a snapshot from the current fence, without moving its
    /// turn sequence backward, and prune through `prune_journal_through`.
    ///
    /// # Errors
    ///
    /// Returns `StaleEpoch` if `epoch` is fenced, and `CorruptData`, writing nothing, if
    /// `prune_journal_through` exceeds `snapshot.last_turn_seq`: that would drop turns the
    /// snapshot does not hold.
    fn put_snapshot(
        &self,
        key: &GrainKey,
        epoch: u64,
        snapshot: &SnapshotRecord,
        prune_journal_through: u64,
    ) -> Result<(), StorageError>;

    /// Atomically replace the whole retained journal with `journal` and, when given, the
    /// snapshot, under the `epoch` fence. Schema rewrite uses this so a failure or crash
    /// leaves either the old records or the rewritten ones, never pruned history.
    ///
    /// # Errors
    ///
    /// Returns `StaleEpoch` if `epoch` is fenced, and `CorruptData` or
    /// `NonMonotonicJournal`, writing nothing, if the snapshot sequence regresses or
    /// `journal` is not strictly ordered after the resulting snapshot.
    fn replace_snapshot_and_journal(
        &self,
        key: &GrainKey,
        epoch: u64,
        snapshot: Option<&SnapshotRecord>,
        journal: &[JournalRecord],
    ) -> Result<(), StorageError>;

    /// Compare-and-append journal records if and only if `epoch == fence.max_epoch` and
    /// `(turn_seq, step_order)` is strictly monotonic after any retained tail record.
    fn append_journal(
        &self,
        key: &GrainKey,
        epoch: u64,
        records: &[JournalRecord],
    ) -> Result<(), StorageError>;

    /// Persist or overwrite a durable reminder under `epoch` fencing.
    fn put_reminder(
        &self,
        key: &GrainKey,
        epoch: u64,
        reminder: &ReminderRecord,
    ) -> Result<(), StorageError>;

    /// Acknowledge the reminder occurrence due at `expected_due_epoch_ms`: delete the
    /// reminder when `next_due_ms` is `None`, or move a repeating reminder forward.
    /// Returns `false`, writing nothing, if the reminder is absent, its stored deadline is
    /// not `expected_due_epoch_ms`, or `next_due_ms` is earlier than that deadline. A late
    /// acknowledgement therefore never consumes a later occurrence. A caller that lost the
    /// result of an advance can confirm it by acknowledging from the new deadline to itself.
    fn ack_or_advance_reminder(
        &self,
        key: &GrainKey,
        epoch: u64,
        reminder_id: ReminderId,
        expected_due_epoch_ms: u64,
        next_due_ms: Option<u64>,
    ) -> Result<bool, StorageError>;

    /// Delete a reminder under `epoch` fencing, whichever occurrence is stored. Returns
    /// `false` if it is absent.
    ///
    /// With a `receipt`, append the journal record it returns for that result, as
    /// [`Self::append_journal`] would, in the same atomic write. A crash then leaves either
    /// both or neither, so a resumed turn never finds its own cancellation already done.
    ///
    /// # Errors
    ///
    /// Returns `StaleEpoch` if `epoch` is fenced, and `NonMonotonicJournal`, writing nothing,
    /// if the receipt does not follow the retained journal.
    fn cancel_reminder(
        &self,
        key: &GrainKey,
        epoch: u64,
        reminder_id: ReminderId,
        receipt: Option<&CancelReceipt<'_>>,
    ) -> Result<bool, StorageError>;

    /// List all pending reminders mapped to shard `shard_idx` out of `shard_count`.
    fn list_shard_reminders(
        &self,
        shard_idx: usize,
        shard_count: usize,
    ) -> Result<Vec<(GrainKey, ReminderRecord)>, StorageError>;

    /// Persist a minority-partition branch record (`PartitionPolicy::Availability`).
    /// The branch ID and its provenance ID must match.
    fn put_branch(&self, key: &GrainKey, branch: &BranchRecord) -> Result<(), StorageError>;

    /// List unmerged minority branches for `key`.
    fn list_branches(&self, key: &GrainKey) -> Result<Vec<BranchRecord>, StorageError>;

    /// Atomically fold the `merged` branches of `key` into its main copy: write `snapshot`
    /// (with its `prune_journal_through` turn) under the `epoch` fence when given, delete the
    /// branches, and seal their IDs so a later [`Self::put_branch`] for one of them fails
    /// with [`StorageError::BranchSealed`] instead of recreating it.
    ///
    /// # Errors
    ///
    /// Returns [`StorageError::BranchChanged`], writing nothing, if any branch in `merged`
    /// is no longer stored exactly as given, and `StaleEpoch` if `epoch` is fenced.
    fn merge_branches(
        &self,
        key: &GrainKey,
        epoch: u64,
        snapshot: Option<(&SnapshotRecord, u64)>,
        merged: &[BranchRecord],
    ) -> Result<(), StorageError>;

    /// Returns `Ok(true)` if `key` currently holds durable state (`snapshot.is_some()` or
    /// `!journal.is_empty()`), or `Ok(false)` if `key` was never persisted or was purged to
    /// a fence-only tombstoned epoch.
    fn has_state(&self, key: &GrainKey) -> Result<bool, StorageError>;

    /// Atomically bump `max_epoch` (fencing off any stale in-flight writer) and discard
    /// `snapshot`, `journal`, `reminders`, and `branches` for `key`, so future activations
    /// of `key` start fresh at a strictly higher epoch. The record keeps only the
    /// monotonic `max_epoch` fence and the IDs of branches already merged, so a late write
    /// of a merged branch still fails with [`StorageError::BranchSealed`].
    ///
    /// A grain host calls this while `key` is reserved against activation, so an
    /// implementation must not activate or call that same grain from inside `purge_grain`;
    /// such a call waits for the purge to finish and never returns.
    ///
    /// Returns `Ok(true)` if `key` was present in the store, or `Ok(false)` if never stored.
    fn purge_grain(&self, key: &GrainKey) -> Result<bool, StorageError>;

    /// Paginate stored grain keys of `grain_type` for background schema compaction.
    /// Start at cursor zero and feed each returned cursor back to the same adapter.
    /// The built-in stores use offsets into the current sorted keys, including
    /// fence-only and branch-only keys. Concurrent key insertion can shift
    /// offsets between calls. Use a quiescent store for a complete traversal.
    fn list_keys_by_type(
        &self,
        grain_type: &Atom,
        cursor: u64,
        limit: usize,
    ) -> Result<ListKeysPage, StorageError>;
}

/// Shared per-grain mutable state and epoch/monotonicity validation used by storage backends.
#[derive(Debug, Default)]
pub(crate) struct GrainRecordState {
    pub max_epoch: u64,
    /// Highest epoch established by `purge_grain`; any branch with `origin_epoch < purged_epoch`
    /// is rejected with [`StorageError::BranchSealed`].
    pub purged_epoch: u64,
    pub snapshot: Option<SnapshotRecord>,
    pub journal: Vec<JournalRecord>,
    pub reminders: BTreeMap<ReminderId, ReminderRecord>,
    pub branches: BTreeMap<BranchId, BranchRecord>,
    /// IDs of branches already merged into the main copy or wiped by purge; never written again.
    pub sealed_branches: BTreeSet<BranchId>,
}

impl GrainRecordState {
    pub(super) fn check_branch_put(&self, branch: &BranchRecord) -> Result<(), StorageError> {
        if self.sealed_branches.contains(&branch.branch_id)
            || branch.origin_epoch < self.purged_epoch
        {
            return Err(StorageError::BranchSealed);
        }
        Ok(())
    }

    pub(super) fn check_branch_merge(&self, merged: &[BranchRecord]) -> Result<(), StorageError> {
        if merged
            .iter()
            .any(|b| self.branches.get(&b.branch_id) != Some(b))
        {
            return Err(StorageError::BranchChanged);
        }
        Ok(())
    }

    pub(super) fn apply_branch_merge(&mut self, ids: impl IntoIterator<Item = BranchId>) {
        for id in ids {
            self.branches.remove(&id);
            self.sealed_branches.insert(id);
        }
    }

    pub(super) fn fenced_record<'a>(
        records: &'a mut BTreeMap<GrainKey, Self>,
        key: &GrainKey,
        epoch: u64,
    ) -> Result<&'a mut Self, StorageError> {
        let record = records
            .get_mut(key)
            .ok_or(StorageError::StaleEpoch(StaleEpoch {
                attempted_epoch: epoch,
                current_epoch: 0,
            }))?;
        record.check_epoch(epoch)?;
        Ok(record)
    }

    pub(super) fn check_epoch(&self, attempted_epoch: u64) -> Result<(), StorageError> {
        if attempted_epoch == 0 || attempted_epoch != self.max_epoch {
            return Err(StorageError::StaleEpoch(StaleEpoch {
                attempted_epoch,
                current_epoch: self.max_epoch,
            }));
        }
        Ok(())
    }

    /// Whether [`GrainStorageAdapter::claim_fence`] has to move the fence from `current`.
    pub(super) fn check_fence_claim(current: u64, epoch: u64) -> Result<bool, StorageError> {
        if epoch == 0 || epoch < current {
            return Err(StorageError::StaleEpoch(StaleEpoch {
                attempted_epoch: epoch,
                current_epoch: current,
            }));
        }
        Ok(epoch > current)
    }

    pub(super) fn next_epoch(current: u64, minimum: u64) -> Result<u64, StorageError> {
        current
            .checked_add(1)
            .map(|epoch| epoch.max(minimum))
            .ok_or_else(|| StorageError::CorruptData("grain storage fence exhausted".into()))
    }

    pub(super) fn publish_fence(&mut self, epoch: u64) -> LoadedGrainRecord {
        self.max_epoch = epoch;
        LoadedGrainRecord {
            epoch,
            snapshot: self.snapshot.clone(),
            journal: self.journal.clone(),
            reminders: self.reminders.values().cloned().collect(),
        }
    }

    /// Last turn the stored snapshot covers.
    pub(super) fn snapshot_seq(&self) -> Option<u64> {
        self.snapshot.as_ref().map(|s| s.last_turn_seq)
    }

    /// Check a snapshot written under the `epoch` fence after one covering `stored_seq`.
    pub(super) fn check_snapshot_write(
        stored_seq: Option<u64>,
        epoch: u64,
        snapshot: &SnapshotRecord,
        prune_journal_through: u64,
    ) -> Result<(), StorageError> {
        if snapshot.epoch != epoch {
            return Err(StorageError::CorruptData(
                "snapshot epoch differs from its writer fence".into(),
            ));
        }
        Self::check_prune(snapshot, prune_journal_through)?;
        Self::check_snapshot(stored_seq, snapshot)
    }

    /// Check that `snapshot` covers every turn its write prunes.
    pub(super) fn check_prune(
        snapshot: &SnapshotRecord,
        prune_journal_through: u64,
    ) -> Result<(), StorageError> {
        if prune_journal_through > snapshot.last_turn_seq {
            return Err(StorageError::CorruptData(
                "journal prune passes the snapshot turn sequence".into(),
            ));
        }
        Ok(())
    }

    pub(super) fn check_snapshot(
        stored_seq: Option<u64>,
        snapshot: &SnapshotRecord,
    ) -> Result<(), StorageError> {
        if stored_seq.is_some_and(|seq| seq > snapshot.last_turn_seq) {
            return Err(StorageError::CorruptData(
                "snapshot turn sequence regresses".into(),
            ));
        }
        Ok(())
    }

    /// Check a [`GrainStorageAdapter::fence_bump_and_snapshot_if_epoch`] write whose
    /// `from_epoch` already matched the stored fence.
    pub(super) fn check_fence_and_snapshot(
        stored_seq: Option<u64>,
        from_epoch: u64,
        new_epoch: u64,
        prune_through: u64,
        snapshot: &SnapshotRecord,
    ) -> Result<(), StorageError> {
        if from_epoch.checked_add(1) != Some(new_epoch) {
            return Err(StorageError::CorruptData(
                "handoff fence does not advance by one".into(),
            ));
        }
        Self::check_snapshot_write(stored_seq, new_epoch, snapshot, prune_through)
    }

    /// Why stored records need no rewrite to `target_schema`, or `None` when they do.
    pub(super) fn rewrite_refusal(
        snapshot: Option<&SnapshotRecord>,
        journal: &[JournalRecord],
        target_schema: u32,
    ) -> Option<RewriteLoadOutcome> {
        let mut older = false;
        let mut newest = target_schema;
        let turn_schemas = journal.iter().filter_map(|rec| match rec {
            JournalRecord::TurnStart { schema, .. } => Some(*schema),
            _ => None,
        });
        for schema in snapshot.map(|s| s.schema).into_iter().chain(turn_schemas) {
            older |= schema < target_schema;
            newest = newest.max(schema);
        }
        if newest > target_schema {
            return Some(RewriteLoadOutcome::NewerSchema {
                found_schema: newest,
            });
        }
        (!older).then_some(RewriteLoadOutcome::UpToDate)
    }

    pub(super) fn apply_put_snapshot(
        &mut self,
        snapshot: &SnapshotRecord,
        prune_journal_through: u64,
    ) {
        self.snapshot = Some(snapshot.clone());
        let pruned = self
            .journal
            .partition_point(|entry| entry.turn_seq() <= prune_journal_through);
        self.journal.drain(..pruned);
    }

    /// Check a [`GrainStorageAdapter::replace_snapshot_and_journal`] write.
    pub(super) fn check_journal_replace(
        &self,
        epoch: u64,
        snapshot: Option<&SnapshotRecord>,
        journal: &[JournalRecord],
    ) -> Result<(), StorageError> {
        Self::check_journal_replace_after(self.snapshot_seq(), epoch, snapshot, journal)
    }

    pub(super) fn check_journal_replace_after(
        stored_seq: Option<u64>,
        epoch: u64,
        snapshot: Option<&SnapshotRecord>,
        journal: &[JournalRecord],
    ) -> Result<(), StorageError> {
        if let Some(snap) = snapshot {
            Self::check_snapshot_write(stored_seq, epoch, snap, snap.last_turn_seq)?;
        }
        let base_seq = snapshot.map(|s| s.last_turn_seq).or(stored_seq);
        Self::check_journal_after(base_seq.map(|seq| (seq, u32::MAX)), journal)
    }

    pub(super) fn apply_journal_replace(
        &mut self,
        snapshot: Option<&SnapshotRecord>,
        journal: &[JournalRecord],
    ) {
        if let Some(snap) = snapshot {
            self.snapshot = Some(snap.clone());
        }
        self.journal = journal.to_vec();
    }

    pub(super) fn check_journal_append(
        &self,
        records: &[JournalRecord],
    ) -> Result<(), StorageError> {
        let cursor = self
            .journal
            .last()
            .map(|rec| (rec.turn_seq(), rec.step_order()))
            .or_else(|| self.snapshot.as_ref().map(|s| (s.last_turn_seq, u32::MAX)));
        Self::check_journal_after(cursor, records)
    }

    pub(super) fn check_journal_after(
        mut cursor: Option<(u64, u32)>,
        records: &[JournalRecord],
    ) -> Result<(), StorageError> {
        for rec in records {
            if let JournalRecord::EffectCompletion { effect_idx, .. } = rec {
                checked_effect_ordinal(*effect_idx)?;
            }
            let next_pos = (rec.turn_seq(), rec.step_order());
            if let Some((last_seq, last_step)) = cursor
                && next_pos <= (last_seq, last_step)
            {
                return Err(StorageError::NonMonotonicJournal {
                    last_seq,
                    last_step,
                    attempted_seq: next_pos.0,
                    attempted_step: next_pos.1,
                });
            }
            cursor = Some(next_pos);
        }
        Ok(())
    }

    /// Whether a [`GrainStorageAdapter::ack_or_advance_reminder`] of the occurrence due at
    /// `expected_due_epoch_ms` applies to the `stored` reminder.
    pub(super) fn check_reminder_ack(
        stored: Option<&ReminderRecord>,
        expected_due_epoch_ms: u64,
        next_due_ms: Option<u64>,
    ) -> Result<bool, StorageError> {
        match stored {
            Some(rec) if rec.schedule.next_due_epoch_ms() == expected_due_epoch_ms => {
                Self::check_reminder_advance(rec, next_due_ms)
            }
            _ => Ok(false),
        }
    }

    /// Whether `existing` can be deleted or moved to `next_due_ms`. WAL recovery replays
    /// acknowledgements through this check: their occurrence matched when they were written.
    pub(super) fn check_reminder_advance(
        existing: &ReminderRecord,
        next_due_ms: Option<u64>,
    ) -> Result<bool, StorageError> {
        match (next_due_ms, existing.schedule) {
            (None, _) => Ok(true),
            (
                Some(next_ms),
                ReminderSchedule::Repeating {
                    next_due_epoch_ms, ..
                },
            ) => Ok(next_ms >= next_due_epoch_ms),
            (Some(_), ReminderSchedule::OneShot { .. }) => Err(StorageError::CorruptData(
                "cannot advance a one-shot reminder".into(),
            )),
        }
    }

    pub(super) fn apply_reminder_ack(&mut self, reminder_id: ReminderId, next_due_ms: Option<u64>) {
        if let Some(next_ms) = next_due_ms {
            let schedule = &mut self
                .reminders
                .get_mut(&reminder_id)
                .expect("validated reminder")
                .schedule;
            let ReminderSchedule::Repeating {
                next_due_epoch_ms, ..
            } = schedule
            else {
                unreachable!("validated repeating reminder");
            };
            *next_due_epoch_ms = next_ms;
        } else {
            self.reminders.remove(&reminder_id);
        }
    }

    pub(super) fn apply_purge(&mut self, next_epoch: u64) {
        self.max_epoch = next_epoch;
        self.purged_epoch = next_epoch;
        self.snapshot = None;
        self.journal = Vec::new();
        self.reminders.clear();
        self.sealed_branches.extend(self.branches.keys().copied());
        self.branches.clear();
    }
}

/// K-way merge pagination across sorted per-shard `BTreeMap<GrainKey, V>` maps.
///
/// Uses `BTreeMap::range` on each shard to jump directly to `grain_type` in `O(log N_shard)`
/// and merges via a min-heap over the shard iterators, cloning only the `<= limit` keys on
/// the returned page instead of cloning and sorting every key in the store.
pub(crate) fn list_keys_by_type_kway<'a, V>(
    maps: &[&'a BTreeMap<GrainKey, V>],
    grain_type: &Atom,
    cursor: u64,
    limit: usize,
) -> ListKeysPage {
    if limit == 0 {
        return ListKeysPage {
            keys: Vec::new(),
            next_cursor: None,
        };
    }

    let lower = GrainKey::new(grain_type.clone(), Vec::new());
    let mut iters: Vec<_> = maps
        .iter()
        .map(|map| {
            map.range((Bound::Included(&lower), Bound::Unbounded))
                .map(|(k, _)| k)
                .take_while(|k| &k.grain_type == grain_type)
        })
        .collect();

    let mut heap: BinaryHeap<Reverse<(&'a GrainKey, usize)>> =
        BinaryHeap::with_capacity(iters.len());
    for (idx, it) in iters.iter_mut().enumerate() {
        if let Some(key) = it.next() {
            heap.push(Reverse((key, idx)));
        }
    }

    let mut skipped = 0u64;
    while skipped < cursor {
        let Some(Reverse((_, idx))) = heap.pop() else {
            return ListKeysPage {
                keys: Vec::new(),
                next_cursor: None,
            };
        };
        if let Some(next_key) = iters[idx].next() {
            heap.push(Reverse((next_key, idx)));
        }
        skipped += 1;
    }

    let mut keys = Vec::with_capacity(limit.min(256));
    while keys.len() < limit {
        let Some(Reverse((key, idx))) = heap.pop() else {
            break;
        };
        keys.push(key.clone());
        if let Some(next_key) = iters[idx].next() {
            heap.push(Reverse((next_key, idx)));
        }
    }

    let next_cursor = (!heap.is_empty()).then(|| cursor.saturating_add(keys.len() as u64));
    ListKeysPage { keys, next_cursor }
}
