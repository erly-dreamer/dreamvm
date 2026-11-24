//! Epoch-fenced storage contract (`GrainStorageAdapter`) and record schemas.

use std::collections::BTreeMap;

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
}

impl JournalRecord {
    /// Sequence number of the turn owning this record.
    #[must_use]
    pub const fn turn_seq(&self) -> u64 {
        match *self {
            Self::TurnStart { turn_seq, .. }
            | Self::EffectCompletion { turn_seq, .. }
            | Self::TurnCommit { turn_seq, .. } => turn_seq,
        }
    }

    /// Monotonic within-turn ordering key: `0` for `TurnStart`, `effect_idx + 1` for
    /// `EffectCompletion`, `u32::MAX` for `TurnCommit`.
    #[must_use]
    pub const fn step_order(&self) -> u32 {
        match *self {
            Self::TurnStart { .. } => 0,
            Self::EffectCompletion { effect_idx, .. } => effect_idx.saturating_add(1),
            Self::TurnCommit { .. } => u32::MAX,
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

/// Bounded page returned by [`GrainStorageAdapter::list_keys_by_type`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ListKeysPage {
    pub keys: Vec<GrainKey>,
    pub next_cursor: Option<u64>,
}

/// Epoch-fenced storage contract backing durable grains, reminders, and availability branches.
pub trait GrainStorageAdapter: Send + Sync + 'static {
    /// Atomically bump `max_epoch = max(max_epoch + 1, min_next_epoch)` and load the
    /// latest snapshot, trailing journal entries, and active reminders.
    fn fence_bump_and_load(
        &self,
        key: &GrainKey,
        min_next_epoch: u64,
    ) -> Result<LoadedGrainRecord, StorageError>;

    /// Atomically store `snapshot` and prune journal records with `turn_seq <= prune_journal_through`
    /// if and only if `epoch == fence.max_epoch`.
    fn put_snapshot(
        &self,
        key: &GrainKey,
        epoch: u64,
        snapshot: &SnapshotRecord,
        prune_journal_through: u64,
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

    /// Acknowledge delivery of `reminder_id`: delete when `next_due_ms` is `None`, or
    /// advance `next_due_epoch_ms` when `Some(next_due_ms)` (`Repeating`).
    fn ack_or_advance_reminder(
        &self,
        key: &GrainKey,
        epoch: u64,
        reminder_id: ReminderId,
        next_due_ms: Option<u64>,
    ) -> Result<bool, StorageError>;

    /// List all pending reminders mapped to shard `shard_idx` out of `shard_count`.
    fn list_shard_reminders(
        &self,
        shard_idx: usize,
        shard_count: usize,
    ) -> Result<Vec<(GrainKey, ReminderRecord)>, StorageError>;

    /// Persist a minority-partition branch record (`PartitionPolicy::Availability`).
    fn put_branch(&self, key: &GrainKey, branch: &BranchRecord) -> Result<(), StorageError>;

    /// List unmerged minority branches for `key`.
    fn list_branches(&self, key: &GrainKey) -> Result<Vec<BranchRecord>, StorageError>;

    /// Delete a reconciled branch for `key`.
    fn delete_branch(&self, key: &GrainKey, branch_id: BranchId) -> Result<bool, StorageError>;

    /// Paginate stored grain keys of `grain_type` for background schema compaction (`rewrite/1`).
    fn list_keys_by_type(
        &self,
        grain_type: &Atom,
        cursor: u64,
        limit: usize,
    ) -> Result<ListKeysPage, StorageError>;
}

/// Shared per-grain mutable state and epoch/monotonicity validation used by storage backends.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct GrainRecordState {
    pub max_epoch: u64,
    pub snapshot: Option<SnapshotRecord>,
    pub journal: Vec<JournalRecord>,
    pub reminders: BTreeMap<ReminderId, ReminderRecord>,
    pub branches: BTreeMap<BranchId, BranchRecord>,
}

impl GrainRecordState {
    pub fn check_epoch(&self, attempted_epoch: u64) -> Result<(), StorageError> {
        if attempted_epoch == 0 || attempted_epoch != self.max_epoch {
            return Err(StorageError::StaleEpoch(StaleEpoch {
                attempted_epoch,
                current_epoch: self.max_epoch,
            }));
        }
        Ok(())
    }

    pub fn fence_bump_and_load(&mut self, min_next_epoch: u64) -> LoadedGrainRecord {
        let next = self.max_epoch.saturating_add(1).max(min_next_epoch).max(1);
        self.max_epoch = next;
        LoadedGrainRecord {
            epoch: next,
            snapshot: self.snapshot.clone(),
            journal: self.journal.clone(),
            reminders: self.reminders.values().cloned().collect(),
        }
    }

    pub fn apply_put_snapshot(
        &mut self,
        epoch: u64,
        snapshot: &SnapshotRecord,
        prune_journal_through: u64,
    ) -> Result<usize, StorageError> {
        self.check_epoch(epoch)?;
        let before = self.journal.len();
        self.snapshot = Some(snapshot.clone());
        self.journal
            .retain(|entry| entry.turn_seq() > prune_journal_through);
        Ok(before.saturating_sub(self.journal.len()))
    }

    pub fn apply_append_journal(
        &mut self,
        epoch: u64,
        records: &[JournalRecord],
    ) -> Result<(), StorageError> {
        self.check_epoch(epoch)?;
        let mut cursor = self
            .journal
            .last()
            .map(|rec| (rec.turn_seq(), rec.step_order()))
            .or_else(|| self.snapshot.as_ref().map(|s| (s.last_turn_seq, u32::MAX)));

        for rec in records {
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
        self.journal.extend(records.iter().cloned());
        Ok(())
    }

    pub fn apply_put_reminder(
        &mut self,
        epoch: u64,
        reminder: &ReminderRecord,
    ) -> Result<(), StorageError> {
        self.check_epoch(epoch)?;
        self.reminders
            .insert(reminder.reminder_id, reminder.clone());
        Ok(())
    }

    pub fn apply_ack_or_advance_reminder(
        &mut self,
        epoch: u64,
        reminder_id: ReminderId,
        next_due_ms: Option<u64>,
    ) -> Result<bool, StorageError> {
        self.check_epoch(epoch)?;
        match next_due_ms {
            None => Ok(self.reminders.remove(&reminder_id).is_some()),
            Some(next_ms) => {
                let Some(existing) = self.reminders.get_mut(&reminder_id) else {
                    return Ok(false);
                };
                match &mut existing.schedule {
                    ReminderSchedule::OneShot { due_epoch_ms } => *due_epoch_ms = next_ms,
                    ReminderSchedule::Repeating {
                        next_due_epoch_ms, ..
                    } => *next_due_epoch_ms = next_ms,
                }
                Ok(true)
            }
        }
    }
}
