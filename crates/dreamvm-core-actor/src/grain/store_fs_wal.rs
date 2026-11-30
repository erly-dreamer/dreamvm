//! Pure-Rust persistent sharded CRC32-framed WAL + atomic snapshot [`GrainStorageAdapter`].

use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use erly_symbols::Atom;

use super::dedup::{DedupEntry, DedupKey};
use super::storage::{
    BranchMeta, BranchRecord, GrainRecordState, GrainStorageAdapter, JournalRecord,
    JournalTurnKind, ListKeysPage, LoadedGrainRecord, ReminderRecord, ReminderSchedule,
    SnapshotPayloadKind, SnapshotRecord, StoreId,
};
use super::store_mem::CachePadded;
use super::types::{BranchId, GrainKey, ReminderId, RequestId, StorageError};

pub const FS_WAL_SHARDS: usize = 64;
const WAL_MAGIC: [u8; 4] = *b"GWAL";
/// Layout version of a frame's payload, written after the magic. It changes whenever the
/// payload encoding does, so a log written in another layout is refused, not misread.
const WAL_FORMAT_VERSION: u32 = 2;
const WAL_HEADER_LEN: usize = 16; // 4B magic + 4B format version + 4B payload len + 4B crc32
const MAX_FRAME_LEN: usize = 64 * 1024 * 1024;
const MIN_JOURNAL_RECORD_LEN: usize = 1 + 8 + 4; // Commit tag, sequence, reply length

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
enum WalTag {
    FenceBump = 1,
    JournalAppend = 2,
    ReminderPut = 4,
    ReminderAck = 5,
    BranchPut = 6,
    SnapshotPut = 8,
    GrainPurge = 9,
    BranchMerge = 10,
    JournalReplace = 11,
}

impl WalTag {
    fn from_u8(tag: u8) -> Result<Self, StorageError> {
        match tag {
            1 => Ok(Self::FenceBump),
            2 => Ok(Self::JournalAppend),
            4 => Ok(Self::ReminderPut),
            5 => Ok(Self::ReminderAck),
            6 => Ok(Self::BranchPut),
            8 => Ok(Self::SnapshotPut),
            9 => Ok(Self::GrainPurge),
            10 => Ok(Self::BranchMerge),
            11 => Ok(Self::JournalReplace),
            other => Err(StorageError::CorruptData(format!(
                "unknown WAL record tag {other}"
            ))),
        }
    }
}

#[derive(Debug)]
struct FsShardState {
    shard_dir: PathBuf,
    wal_path: PathBuf,
    records: BTreeMap<GrainKey, GrainRecordState>,
    // Snapshot and journal bytes a compaction can reclaim.
    superseded_bytes: u64,
    recovery_required: bool,
}

/// Configuration for [`FsWalGrainStore`].
#[derive(Clone, Debug)]
pub struct FsWalConfig {
    /// Whether to sync WAL writes and directory entries when publishing files.
    pub fsync_on_write: bool,
}

impl Default for FsWalConfig {
    fn default() -> Self {
        Self {
            fsync_on_write: true,
        }
    }
}

/// Pure-Rust persistent sharded WAL + atomic snapshot [`GrainStorageAdapter`].
///
/// Share one open store per directory. A second open returns a storage I/O error
/// until the first store drops, including when the directory is reached by a different path.
///
/// Recovery truncates a torn tail, including a checksum mismatch followed by
/// only zero-filled space or end of file. If write rollback fails, reopen the
/// store before writing to that shard again.
/// A snapshot and its journal prune commit in the same frame. After commit,
/// compaction rewrites the segment once superseded bytes exceed the live bytes.
#[derive(Debug)]
pub struct FsWalGrainStore {
    root: PathBuf,
    config: FsWalConfig,
    shards: Box<[CachePadded<Mutex<FsShardState>>]>,
    id: StoreId,
    _root_lock: File,
}

impl FsWalGrainStore {
    /// Open or initialize a persistent [`FsWalGrainStore`] rooted at `root`.
    pub fn open(root: impl AsRef<Path>) -> Result<Self, StorageError> {
        Self::open_with_config(root, FsWalConfig::default())
    }

    /// Open or initialize a persistent [`FsWalGrainStore`] with custom durability settings.
    pub fn open_with_config(
        root: impl AsRef<Path>,
        config: FsWalConfig,
    ) -> Result<Self, StorageError> {
        let root = root.as_ref().to_path_buf();
        create_owner_dir_all(&root).map_err(io_err)?;
        set_owner_dir_permissions(&root);
        // Keep the lock file at a stable inode across WAL compaction and store opens.
        let lock_path = root.join("store.lock");
        let root_lock = owner_only_options()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(&lock_path)
            .map_err(io_err)?;
        set_owner_file_permissions(&lock_path);
        root_lock.try_lock().map_err(|err| match err {
            std::fs::TryLockError::WouldBlock => {
                StorageError::Io("grain store is already open".into())
            }
            std::fs::TryLockError::Error(err) => io_err(err),
        })?;

        let id = read_or_create_store_id(&root.join("store.id"), config.fsync_on_write)?;

        let mut shards = Vec::with_capacity(FS_WAL_SHARDS);
        for shard_idx in 0..FS_WAL_SHARDS {
            let shard_dir = root.join(format!("shard_{shard_idx:02}"));
            create_owner_dir_all(&shard_dir).map_err(io_err)?;
            set_owner_dir_permissions(&shard_dir);
            let wal_path = shard_dir.join("wal.log");
            if wal_path.exists() {
                set_owner_file_permissions(&wal_path);
            }
            let mut records = BTreeMap::new();
            let superseded_bytes = recover_shard_wal(&wal_path, shard_idx, &mut records)?;
            if config.fsync_on_write && wal_path.exists() {
                // Establish directory durability again after any uncertain rename.
                sync_dir(&shard_dir)?;
            }
            shards.push(CachePadded(Mutex::new(FsShardState {
                shard_dir,
                wal_path,
                records,
                superseded_bytes,
                recovery_required: false,
            })));
        }

        if config.fsync_on_write {
            sync_dir(&root)?;
        }

        Ok(Self {
            root,
            config,
            shards: shards.into_boxed_slice(),
            id,
            _root_lock: root_lock,
        })
    }

    /// Root directory of this store.
    #[must_use]
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Inspect current WAL byte size on disk for the shard owning `key`.
    pub fn wal_file_len(&self, key: &GrainKey) -> Result<u64, StorageError> {
        let idx = key.shard_index(self.shards.len());
        let shard = self.shards[idx].0.lock().expect("fs wal shard poisoned");
        match fs::metadata(&shard.wal_path) {
            Ok(meta) => Ok(meta.len()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(0),
            Err(e) => Err(io_err(e)),
        }
    }

    /// Path to the shard's WAL file owning `key` (useful for crash/torn-tail tests).
    #[must_use]
    pub fn wal_path_for_key(&self, key: &GrainKey) -> PathBuf {
        let idx = key.shard_index(self.shards.len());
        let shard = self.shards[idx].0.lock().expect("fs wal shard poisoned");
        shard.wal_path.clone()
    }

    fn append_wal_frame(
        &self,
        shard: &mut FsShardState,
        payload: &[u8],
    ) -> Result<u64, StorageError> {
        if shard.recovery_required {
            return Err(StorageError::Io(
                "reopen grain store after an uncertain WAL write".into(),
            ));
        }
        let frame = encode_framed(payload)?;
        let mut file = owner_only_options()
            .create(true)
            .append(true)
            .open(&shard.wal_path)
            .map_err(io_err)?;
        let original_len = file.metadata().map_err(io_err)?.len();
        if original_len == 0 {
            set_owner_file_permissions(&shard.wal_path);
        }
        let sync = |file: &File| {
            if self.config.fsync_on_write {
                file.sync_all()?;
            }
            Ok(())
        };
        let result = file
            .write_all(&frame)
            .and_then(|()| sync(&file))
            .map_err(io_err)
            .and_then(|()| {
                if self.config.fsync_on_write && original_len == 0 {
                    sync_dir(&shard.shard_dir)?;
                }
                Ok(())
            });
        if let Err(err) = result {
            if let Err(rollback) = file.set_len(original_len).and_then(|()| sync(&file)) {
                shard.recovery_required = true;
                return Err(StorageError::Io(format!(
                    "{err}; WAL rollback failed: {rollback}"
                )));
            }
            return Err(err);
        }
        Ok(original_len + frame.len() as u64)
    }

    /// Publish a journal replacement too large for one WAL frame by rewriting the shard's
    /// WAL, which splits the journal across frames and replaces the file in one rename.
    /// A failed rewrite leaves the record as it was.
    fn replace_by_compaction(
        &self,
        shard: &mut FsShardState,
        key: &GrainKey,
        snapshot: Option<&SnapshotRecord>,
        journal: &[JournalRecord],
    ) -> Result<(), StorageError> {
        if shard.recovery_required {
            return Err(StorageError::Io(
                "reopen grain store after an uncertain WAL write".into(),
            ));
        }
        let rec = shard.records.get_mut(key).expect("fenced record");
        let previous = (rec.snapshot.clone(), core::mem::take(&mut rec.journal));
        rec.apply_journal_replace(snapshot, journal);
        if let Err(err) = self.compact_shard_wal(shard) {
            let rec = shard.records.get_mut(key).expect("fenced record");
            (rec.snapshot, rec.journal) = previous;
            return Err(err);
        }
        shard.superseded_bytes = 0;
        Ok(())
    }

    fn compact_shard_wal(&self, shard: &mut FsShardState) -> Result<(), StorageError> {
        let tmp_path = shard.shard_dir.join("wal.log.tmp");
        {
            let mut file = owner_only_options()
                .create(true)
                .write(true)
                .truncate(true)
                .open(&tmp_path)
                .map_err(io_err)?;
            set_owner_file_permissions(&tmp_path);

            for (key, state) in &shard.records {
                if state.max_epoch > 0 {
                    let payload = encode_wal_fence_bump(key, state.max_epoch);
                    file.write_all(&encode_framed(&payload)?).map_err(io_err)?;
                }
                let key_len = key.grain_type.as_str().len() + key.grain_id.len();
                let header_len = journal_frame_header_len(key_len) - WAL_HEADER_LEN as u64;
                let mut journal = state.journal.as_slice();
                while !journal.is_empty() {
                    let mut payload_len = header_len;
                    let count = journal
                        .iter()
                        .take_while(|record| {
                            payload_len += journal_record_len(record);
                            payload_len <= MAX_FRAME_LEN as u64
                        })
                        .count();
                    if count == 0 {
                        return Err(StorageError::CorruptData(
                            "journal record exceeds WAL frame limit".into(),
                        ));
                    }
                    let (entries, rest) = journal.split_at(count);
                    let payload = encode_wal_journal_append(key, state.max_epoch, entries);
                    file.write_all(&encode_framed(&payload)?).map_err(io_err)?;
                    journal = rest;
                }
                if let Some(snapshot) = &state.snapshot {
                    // The rewritten journal is already pruned.
                    let payload = encode_wal_snapshot(key, state.max_epoch, snapshot, 0);
                    file.write_all(&encode_framed(&payload)?).map_err(io_err)?;
                }
                for rem in state.reminders.values() {
                    let payload = encode_wal_reminder_put(key, state.max_epoch, rem);
                    file.write_all(&encode_framed(&payload)?).map_err(io_err)?;
                }
                for branch in state.branches.values() {
                    let payload = encode_wal_branch_put(key, branch);
                    file.write_all(&encode_framed(&payload)?).map_err(io_err)?;
                }
                if !state.sealed_branches.is_empty() {
                    let sealed: Vec<BranchId> = state.sealed_branches.iter().copied().collect();
                    let payload = encode_wal_branch_merge(key, state.max_epoch, None, &sealed);
                    file.write_all(&encode_framed(&payload)?).map_err(io_err)?;
                }
            }

            if self.config.fsync_on_write {
                file.sync_all().map_err(io_err)?;
            }
        }
        fs::rename(&tmp_path, &shard.wal_path).map_err(io_err)?;
        if self.config.fsync_on_write
            && let Err(err) = sync_dir(&shard.shard_dir)
        {
            // The rename happened, but further writes may land on an inode
            // whose directory entry is not durable yet.
            shard.recovery_required = true;
            return Err(err);
        }
        Ok(())
    }
}

impl GrainStorageAdapter for FsWalGrainStore {
    /// The ID kept in the store directory's `store.id` file, created on the first open.
    fn store_id(&self) -> StoreId {
        self.id
    }

    fn fence_bump_and_load(
        &self,
        key: &GrainKey,
        min_next_epoch: u64,
    ) -> Result<LoadedGrainRecord, StorageError> {
        let idx = key.shard_index(self.shards.len());
        let mut shard = self.shards[idx].0.lock().expect("fs wal shard poisoned");
        let current = shard.records.get(key).map_or(0, |r| r.max_epoch);
        let next_epoch = GrainRecordState::next_epoch(current, min_next_epoch)?;
        let payload = encode_wal_fence_bump(key, next_epoch);
        self.append_wal_frame(&mut shard, &payload)?;
        let rec = shard.records.entry(key.clone()).or_default();
        Ok(rec.publish_fence(next_epoch))
    }

    fn put_snapshot(
        &self,
        key: &GrainKey,
        epoch: u64,
        snapshot: &SnapshotRecord,
        prune_journal_through: u64,
    ) -> Result<(), StorageError> {
        let idx = key.shard_index(self.shards.len());
        let mut shard = self.shards[idx].0.lock().expect("fs wal shard poisoned");
        let rec = GrainRecordState::fenced_record(&mut shard.records, key, epoch)?;
        rec.check_snapshot_write(epoch, snapshot)?;
        let payload = encode_wal_snapshot(key, epoch, snapshot, prune_journal_through);
        let wal_len = self.append_wal_frame(&mut shard, &payload)?;

        let key_len = key.grain_type.as_str().len() + key.grain_id.len();
        let rec = shard.records.get_mut(key).expect("fenced record");
        shard.superseded_bytes += replace_snapshot(rec, key_len, snapshot, prune_journal_through);
        if shard.superseded_bytes > wal_len.saturating_sub(shard.superseded_bytes) {
            // The snapshot and prune already committed in the WAL.
            match self.compact_shard_wal(&mut shard) {
                Ok(()) => shard.superseded_bytes = 0,
                Err(err) => tracing::warn!(
                    shard = idx,
                    error = %err,
                    recovery_required = shard.recovery_required,
                    "grain WAL compaction failed"
                ),
            }
        }
        Ok(())
    }

    fn replace_snapshot_and_journal(
        &self,
        key: &GrainKey,
        epoch: u64,
        snapshot: Option<&SnapshotRecord>,
        journal: &[JournalRecord],
    ) -> Result<(), StorageError> {
        let idx = key.shard_index(self.shards.len());
        let mut shard = self.shards[idx].0.lock().expect("fs wal shard poisoned");
        let rec = GrainRecordState::fenced_record(&mut shard.records, key, epoch)?;
        rec.check_journal_replace(epoch, snapshot, journal)?;
        let payload = encode_wal_journal_replace(key, epoch, snapshot, journal);
        if payload.len() > MAX_FRAME_LEN {
            return self.replace_by_compaction(&mut shard, key, snapshot, journal);
        }
        let wal_len = self.append_wal_frame(&mut shard, &payload)?;

        let key_len = key.grain_type.as_str().len() + key.grain_id.len();
        let rec = shard.records.get_mut(key).expect("fenced record");
        shard.superseded_bytes += replace_journal(rec, key_len, snapshot, journal);
        if shard.superseded_bytes > wal_len.saturating_sub(shard.superseded_bytes) {
            // The replacement already committed in the WAL.
            match self.compact_shard_wal(&mut shard) {
                Ok(()) => shard.superseded_bytes = 0,
                Err(err) => tracing::warn!(
                    shard = idx,
                    error = %err,
                    recovery_required = shard.recovery_required,
                    "grain WAL compaction failed"
                ),
            }
        }
        Ok(())
    }

    fn append_journal(
        &self,
        key: &GrainKey,
        epoch: u64,
        records: &[JournalRecord],
    ) -> Result<(), StorageError> {
        let idx = key.shard_index(self.shards.len());
        let mut shard = self.shards[idx].0.lock().expect("fs wal shard poisoned");
        let rec = GrainRecordState::fenced_record(&mut shard.records, key, epoch)?;
        rec.check_journal_append(records)?;
        if records.is_empty() {
            return Ok(());
        }
        let had_journal = !rec.journal.is_empty();
        let payload = encode_wal_journal_append(key, epoch, records);
        self.append_wal_frame(&mut shard, &payload)?;
        if had_journal {
            let key_len = key.grain_type.as_str().len() + key.grain_id.len();
            shard.superseded_bytes += journal_frame_header_len(key_len);
        }
        shard
            .records
            .get_mut(key)
            .expect("fenced record")
            .journal
            .extend_from_slice(records);
        Ok(())
    }

    fn put_reminder(
        &self,
        key: &GrainKey,
        epoch: u64,
        reminder: &ReminderRecord,
    ) -> Result<(), StorageError> {
        let idx = key.shard_index(self.shards.len());
        let mut shard = self.shards[idx].0.lock().expect("fs wal shard poisoned");
        GrainRecordState::fenced_record(&mut shard.records, key, epoch)?;
        let payload = encode_wal_reminder_put(key, epoch, reminder);
        self.append_wal_frame(&mut shard, &payload)?;
        let rec = shard.records.get_mut(key).expect("fenced record");
        rec.reminders.insert(reminder.reminder_id, reminder.clone());
        Ok(())
    }

    fn ack_or_advance_reminder(
        &self,
        key: &GrainKey,
        epoch: u64,
        reminder_id: ReminderId,
        next_due_ms: Option<u64>,
    ) -> Result<bool, StorageError> {
        let idx = key.shard_index(self.shards.len());
        let mut shard = self.shards[idx].0.lock().expect("fs wal shard poisoned");
        let rec = GrainRecordState::fenced_record(&mut shard.records, key, epoch)?;
        if !rec.check_reminder_ack(reminder_id, next_due_ms)? {
            return Ok(false);
        }
        let payload = encode_wal_reminder_ack(key, epoch, reminder_id, next_due_ms);
        self.append_wal_frame(&mut shard, &payload)?;
        let rec = shard.records.get_mut(key).expect("fenced record");
        rec.apply_reminder_ack(reminder_id, next_due_ms);
        Ok(true)
    }

    fn list_shard_reminders(
        &self,
        shard_idx: usize,
        shard_count: usize,
    ) -> Result<Vec<(GrainKey, ReminderRecord)>, StorageError> {
        if shard_count == 0 || shard_idx >= shard_count {
            return Ok(Vec::new());
        }
        let mut out = Vec::new();
        for stripe in &self.shards {
            let shard = stripe.0.lock().expect("fs wal shard poisoned");
            for (key, rec) in &shard.records {
                if key.shard_index(shard_count) == shard_idx {
                    for rem in rec.reminders.values() {
                        out.push((key.clone(), rem.clone()));
                    }
                }
            }
        }
        Ok(out)
    }

    fn put_branch(&self, key: &GrainKey, branch: &BranchRecord) -> Result<(), StorageError> {
        let idx = key.shard_index(self.shards.len());
        let mut shard = self.shards[idx].0.lock().expect("fs wal shard poisoned");
        if let Some(rec) = shard.records.get(key) {
            rec.check_branch_put(branch)?;
        }
        let payload = encode_wal_branch_put(key, branch);
        self.append_wal_frame(&mut shard, &payload)?;
        let rec = shard.records.entry(key.clone()).or_default();
        rec.branches.insert(branch.branch_id, branch.clone());
        Ok(())
    }

    fn list_branches(&self, key: &GrainKey) -> Result<Vec<BranchRecord>, StorageError> {
        let idx = key.shard_index(self.shards.len());
        let shard = self.shards[idx].0.lock().expect("fs wal shard poisoned");
        Ok(shard
            .records
            .get(key)
            .map(|rec| rec.branches.values().cloned().collect())
            .unwrap_or_default())
    }

    fn merge_branches(
        &self,
        key: &GrainKey,
        epoch: u64,
        snapshot: Option<(&SnapshotRecord, u64)>,
        merged: &[BranchRecord],
    ) -> Result<(), StorageError> {
        let idx = key.shard_index(self.shards.len());
        let mut shard = self.shards[idx].0.lock().expect("fs wal shard poisoned");
        let rec = match snapshot {
            Some(_) => GrainRecordState::fenced_record(&mut shard.records, key, epoch)?,
            None => shard.records.entry(key.clone()).or_default(),
        };
        rec.check_branch_merge(merged)?;
        if let Some((snap, _)) = snapshot {
            rec.check_snapshot_write(epoch, snap)?;
        }
        let ids: Vec<BranchId> = merged.iter().map(|b| b.branch_id).collect();
        let payload = encode_wal_branch_merge(key, epoch, snapshot, &ids);
        self.append_wal_frame(&mut shard, &payload)?;
        let key_len = key.grain_type.as_str().len() + key.grain_id.len();
        let rec = shard.records.get_mut(key).expect("merged record");
        let superseded = snapshot.map_or(0, |(snap, prune_journal_through)| {
            replace_snapshot(rec, key_len, snap, prune_journal_through)
        });
        rec.apply_branch_merge(ids);
        shard.superseded_bytes += superseded;
        Ok(())
    }

    fn has_state(&self, key: &GrainKey) -> Result<bool, StorageError> {
        let idx = key.shard_index(self.shards.len());
        let shard = self.shards[idx].0.lock().expect("fs wal shard poisoned");
        Ok(shard
            .records
            .get(key)
            .is_some_and(|rec| rec.snapshot.is_some() || !rec.journal.is_empty()))
    }

    fn purge_grain(&self, key: &GrainKey) -> Result<bool, StorageError> {
        let idx = key.shard_index(self.shards.len());
        let mut shard = self.shards[idx].0.lock().expect("fs wal shard poisoned");
        let Some(current_epoch) = shard.records.get(key).map(|r| r.max_epoch) else {
            return Ok(false);
        };
        let next_epoch = GrainRecordState::next_epoch(current_epoch, 0)?;
        let payload = encode_wal_grain_purge(key, next_epoch);
        let wal_len = self.append_wal_frame(&mut shard, &payload)?;

        let key_len = key.grain_type.as_str().len() + key.grain_id.len();
        let reclaimed = {
            let rec = shard.records.get_mut(key).expect("purged record");
            let bytes = purged_record_bytes(rec, key_len);
            rec.apply_purge(next_epoch);
            bytes
        };
        shard.superseded_bytes += reclaimed;
        if shard.superseded_bytes > wal_len.saturating_sub(shard.superseded_bytes) {
            match self.compact_shard_wal(&mut shard) {
                Ok(()) => shard.superseded_bytes = 0,
                Err(err) => tracing::warn!(
                    shard = idx,
                    error = %err,
                    recovery_required = shard.recovery_required,
                    "grain WAL compaction after purge failed"
                ),
            }
        }
        Ok(true)
    }

    fn list_keys_by_type(
        &self,
        grain_type: &Atom,
        cursor: u64,
        limit: usize,
    ) -> Result<ListKeysPage, StorageError> {
        if limit == 0 {
            return Ok(ListKeysPage {
                keys: Vec::new(),
                next_cursor: None,
            });
        }
        let mut matching = Vec::new();
        for stripe in &self.shards {
            let shard = stripe.0.lock().expect("fs wal shard poisoned");
            for key in shard.records.keys() {
                if &key.grain_type == grain_type {
                    matching.push(key.clone());
                }
            }
        }
        matching.sort();
        let start = usize::try_from(cursor).unwrap_or(matching.len());
        if start >= matching.len() {
            return Ok(ListKeysPage {
                keys: Vec::new(),
                next_cursor: None,
            });
        }
        let end = start.saturating_add(limit).min(matching.len());
        let keys = matching[start..end].to_vec();
        let next_cursor = if end < matching.len() {
            Some(end as u64)
        } else {
            None
        };
        Ok(ListKeysPage { keys, next_cursor })
    }
}

/// The store's ID from `path`, or a new random one written there when the store is new. The
/// caller holds the store's directory lock, so no other open races this one.
fn read_or_create_store_id(path: &Path, fsync: bool) -> Result<StoreId, StorageError> {
    match std::fs::read_to_string(path) {
        Ok(text) => u128::from_str_radix(text.trim(), 16)
            .map(StoreId)
            .map_err(|_| {
                StorageError::CorruptData(format!("unreadable store ID in {}", path.display()))
            }),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            let id = StoreId::random();
            let tmp = path.with_extension("id.tmp");
            let mut file = owner_only_options()
                .create(true)
                .truncate(true)
                .write(true)
                .open(&tmp)
                .map_err(io_err)?;
            file.write_all(format!("{:032x}\n", id.0).as_bytes())
                .map_err(io_err)?;
            if fsync {
                file.sync_all().map_err(io_err)?;
            }
            drop(file);
            std::fs::rename(&tmp, path).map_err(io_err)?;
            set_owner_file_permissions(path);
            if fsync && let Some(dir) = path.parent() {
                sync_dir(dir)?;
            }
            Ok(id)
        }
        Err(err) => Err(io_err(err)),
    }
}

fn io_err(err: std::io::Error) -> StorageError {
    StorageError::Io(err.to_string())
}

fn sync_dir(dir: &Path) -> Result<(), StorageError> {
    File::open(dir)
        .and_then(|handle| handle.sync_all())
        .map_err(io_err)
}

fn encode_framed(payload: &[u8]) -> Result<Vec<u8>, StorageError> {
    if payload.len() > MAX_FRAME_LEN {
        return Err(StorageError::RecordTooLarge {
            len: payload.len() as u64,
            max: MAX_FRAME_LEN as u64,
        });
    }
    let len = payload.len() as u32;
    let crc = crc32fast::hash(payload);
    let mut out = Vec::with_capacity(WAL_HEADER_LEN + payload.len());
    out.extend_from_slice(&WAL_MAGIC);
    out.extend_from_slice(&WAL_FORMAT_VERSION.to_le_bytes());
    out.extend_from_slice(&len.to_le_bytes());
    out.extend_from_slice(&crc.to_le_bytes());
    out.extend_from_slice(payload);
    Ok(out)
}

fn recover_shard_wal(
    wal_path: &Path,
    shard_idx: usize,
    records: &mut BTreeMap<GrainKey, GrainRecordState>,
) -> Result<u64, StorageError> {
    let mut file = match OpenOptions::new().read(true).write(true).open(wal_path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(0),
        Err(e) => return Err(io_err(e)),
    };

    let file_len = file.metadata().map_err(io_err)?.len();
    let mut offset = 0;
    let mut superseded_bytes = 0;
    let mut payload = Vec::new();

    while file_len - offset >= WAL_HEADER_LEN as u64 {
        let (magic, version, len, expected_crc) = read_frame_header(&mut file)?;
        if magic != WAL_MAGIC {
            if magic == [0; 4]
                && version == 0
                && len == 0
                && expected_crc == 0
                && remaining_is_zero(&mut file)?
            {
                break;
            }
            return Err(StorageError::CorruptData(format!(
                "bad WAL magic at offset {offset} in {}",
                wal_path.display()
            )));
        }
        if version != WAL_FORMAT_VERSION {
            return Err(StorageError::CorruptData(format!(
                "WAL format version {version} at offset {offset} in {} is not the supported \
                 version {WAL_FORMAT_VERSION}",
                wal_path.display()
            )));
        }
        if len > MAX_FRAME_LEN {
            return Err(StorageError::CorruptData(format!(
                "WAL frame length {len} exceeds MAX_FRAME_LEN at offset {offset} in {}",
                wal_path.display()
            )));
        }
        let frame_len = WAL_HEADER_LEN as u64 + len as u64;
        if frame_len > file_len - offset {
            break;
        }
        payload.resize(len, 0);
        file.read_exact(&mut payload).map_err(io_err)?;
        if crc32fast::hash(&payload) != expected_crc {
            if remaining_is_zero(&mut file)? {
                break;
            }
            return Err(StorageError::CorruptData(format!(
                "WAL CRC32 mismatch at offset {offset} in {}",
                wal_path.display()
            )));
        }
        superseded_bytes += apply_wal_payload(&payload, shard_idx, records)?;
        offset += frame_len;
    }

    if offset < file_len {
        // Incomplete frame, bad tail checksum, or zero-filled space at the end.
        file.set_len(offset).map_err(io_err)?;
        file.sync_all().map_err(io_err)?;
    }
    Ok(superseded_bytes)
}

/// A frame header's magic, format version, payload length and payload CRC32.
fn read_frame_header(file: &mut File) -> Result<([u8; 4], u32, usize, u32), StorageError> {
    let mut header = [0; WAL_HEADER_LEN];
    file.read_exact(&mut header).map_err(io_err)?;
    let magic = header[..4].try_into().unwrap();
    let version = u32::from_le_bytes(header[4..8].try_into().unwrap());
    let len = u32::from_le_bytes(header[8..12].try_into().unwrap()) as usize;
    let crc = u32::from_le_bytes(header[12..].try_into().unwrap());
    Ok((magic, version, len, crc))
}

fn remaining_is_zero(file: &mut File) -> Result<bool, StorageError> {
    let mut buf = [0; 8192];
    loop {
        let read = file.read(&mut buf).map_err(io_err)?;
        if read == 0 {
            return Ok(true);
        }
        if buf[..read].iter().any(|&byte| byte != 0) {
            return Ok(false);
        }
    }
}

fn apply_wal_payload(
    payload: &[u8],
    shard_idx: usize,
    records: &mut BTreeMap<GrainKey, GrainRecordState>,
) -> Result<u64, StorageError> {
    let mut dec = Decoder::new(payload);
    let tag = WalTag::from_u8(dec.read_u8()?)?;
    let key = dec.read_key()?;
    if key.shard_index(FS_WAL_SHARDS) != shard_idx {
        return Err(StorageError::CorruptData(
            "WAL key belongs to another shard".into(),
        ));
    }
    let key_len = key.grain_type.as_str().len() + key.grain_id.len();
    let rec = records.entry(key).or_default();
    let mut superseded_bytes = 0;
    match tag {
        WalTag::FenceBump => {
            let epoch = dec.read_u64()?;
            if epoch <= rec.max_epoch {
                return Err(StorageError::CorruptData(
                    "WAL fence does not advance".into(),
                ));
            }
            rec.max_epoch = epoch;
        }
        WalTag::JournalAppend => {
            let epoch = dec.read_u64()?;
            let entries = dec.read_journal_records()?;
            rec.check_epoch(epoch)?;
            rec.check_journal_append(&entries)?;
            if !rec.journal.is_empty() {
                superseded_bytes += journal_frame_header_len(key_len);
            }
            rec.journal.extend(entries);
        }
        WalTag::SnapshotPut => {
            let epoch = dec.read_u64()?;
            let prune_through = dec.read_u64()?;
            let snapshot = dec.read_snapshot()?;
            rec.check_epoch(epoch)?;
            // Compaction republishes a snapshot written under an earlier fence.
            if snapshot.epoch == 0
                || snapshot.epoch > epoch
                || (prune_through != 0 && snapshot.epoch != epoch)
            {
                return Err(StorageError::CorruptData(
                    "WAL snapshot epoch differs from its writer fence".into(),
                ));
            }
            rec.check_snapshot(&snapshot)?;
            superseded_bytes = replace_snapshot(rec, key_len, &snapshot, prune_through);
        }
        WalTag::JournalReplace => {
            let epoch = dec.read_u64()?;
            let snapshot = if dec.read_u8()? == 1 {
                Some(dec.read_snapshot()?)
            } else {
                None
            };
            let journal = dec.read_journal_records()?;
            rec.check_epoch(epoch)?;
            rec.check_journal_replace(epoch, snapshot.as_ref(), &journal)?;
            superseded_bytes = replace_journal(rec, key_len, snapshot.as_ref(), &journal);
        }
        WalTag::ReminderPut => {
            let epoch = dec.read_u64()?;
            let reminder = dec.read_reminder()?;
            rec.check_epoch(epoch)?;
            rec.reminders.insert(reminder.reminder_id, reminder);
        }
        WalTag::ReminderAck => {
            let epoch = dec.read_u64()?;
            let reminder_id = ReminderId(dec.read_u128()?);
            let next_due_ms = dec.read_opt_u64()?;
            rec.check_epoch(epoch)?;
            if rec.check_reminder_ack(reminder_id, next_due_ms)? {
                rec.apply_reminder_ack(reminder_id, next_due_ms);
            }
        }
        WalTag::BranchPut => {
            let branch = dec.read_branch()?;
            rec.branches.insert(branch.branch_id, branch);
        }
        WalTag::BranchMerge => {
            let epoch = dec.read_u64()?;
            if dec.read_u8()? == 1 {
                let prune_through = dec.read_u64()?;
                let snapshot = dec.read_snapshot()?;
                rec.check_epoch(epoch)?;
                if snapshot.epoch != epoch {
                    return Err(StorageError::CorruptData(
                        "WAL merge snapshot epoch differs from its writer fence".into(),
                    ));
                }
                rec.check_snapshot(&snapshot)?;
                superseded_bytes = replace_snapshot(rec, key_len, &snapshot, prune_through);
            }
            let count = dec.read_u64()?;
            let mut ids = Vec::new();
            for _ in 0..count {
                ids.push(BranchId(dec.read_u128()?));
            }
            rec.apply_branch_merge(ids);
        }
        WalTag::GrainPurge => {
            let epoch = dec.read_u64()?;
            if epoch <= rec.max_epoch {
                return Err(StorageError::CorruptData(
                    "WAL purge fence does not advance".into(),
                ));
            }
            superseded_bytes = purged_record_bytes(rec, key_len);
            rec.apply_purge(epoch);
        }
    }
    dec.finish()?;
    Ok(superseded_bytes)
}

// ============================================================================
// Compact Binary Codec (Zero External Serde Dep, Safe Rust Only)
// ============================================================================

struct Encoder(Vec<u8>);

impl Encoder {
    fn new() -> Self {
        Self(Vec::new())
    }
    fn push_u8(&mut self, v: u8) {
        self.0.push(v);
    }
    fn push_u32(&mut self, v: u32) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn push_u64(&mut self, v: u64) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn push_u128(&mut self, v: u128) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn push_bytes(&mut self, b: &[u8]) {
        self.push_u32(b.len() as u32);
        self.0.extend_from_slice(b);
    }
    fn push_str(&mut self, s: &str) {
        self.push_bytes(s.as_bytes());
    }
    fn push_key(&mut self, key: &GrainKey) {
        self.push_str(key.grain_type.as_str());
        self.push_bytes(&key.grain_id);
    }
    fn push_snapshot(&mut self, s: &SnapshotRecord) {
        self.push_u64(s.epoch);
        self.push_u64(s.last_turn_seq);
        self.push_u32(s.schema);
        self.push_u8(s.payload_kind as u8);
        self.push_bytes(&s.bytes);
        self.push_u32(s.dedup_entries.len() as u32);
        for d in &s.dedup_entries {
            self.push_u8(d.key.kind() as u8);
            self.push_u128(d.key.request_id().0);
            self.push_bytes(&d.reply_bytes);
        }
    }
    fn push_journal_record(&mut self, rec: &JournalRecord) {
        match rec {
            JournalRecord::TurnStart {
                turn_seq,
                schema,
                request_id,
                kind,
                payload,
            } => {
                self.push_u8(1);
                self.push_u64(*turn_seq);
                self.push_u32(*schema);
                match request_id {
                    Some(id) => {
                        self.push_u8(1);
                        self.push_u128(id.0);
                    }
                    None => self.push_u8(0),
                }
                self.push_u8(*kind as u8);
                self.push_bytes(payload);
            }
            JournalRecord::EffectCompletion {
                turn_seq,
                effect_idx,
                result_bytes,
            } => {
                self.push_u8(2);
                self.push_u64(*turn_seq);
                self.push_u32(*effect_idx);
                self.push_bytes(result_bytes);
            }
            JournalRecord::TurnCommit {
                turn_seq,
                reply_bytes,
            } => {
                self.push_u8(3);
                self.push_u64(*turn_seq);
                self.push_bytes(reply_bytes);
            }
            JournalRecord::TurnAbort {
                turn_seq,
                reply_bytes,
            } => {
                self.push_u8(4);
                self.push_u64(*turn_seq);
                self.push_u8(u8::from(reply_bytes.is_some()));
                self.push_bytes(reply_bytes.as_deref().unwrap_or_default());
            }
        }
    }
    fn push_reminder(&mut self, r: &ReminderRecord) {
        self.push_u128(r.reminder_id.0);
        self.push_str(&r.name);
        match r.schedule {
            ReminderSchedule::OneShot { due_epoch_ms } => {
                self.push_u8(1);
                self.push_u64(due_epoch_ms);
            }
            ReminderSchedule::Repeating {
                next_due_epoch_ms,
                interval_ms,
            } => {
                self.push_u8(2);
                self.push_u64(next_due_epoch_ms);
                self.push_u64(interval_ms);
            }
        }
        self.push_bytes(&r.payload);
    }
    fn push_branch(&mut self, b: &BranchRecord) {
        self.push_u128(b.branch_id.0);
        self.push_u32(b.schema);
        match &b.snapshot {
            Some(snap) => {
                self.push_u8(1);
                self.push_snapshot(snap);
            }
            None => self.push_u8(0),
        }
        self.push_u32(b.journal_entries.len() as u32);
        for rec in &b.journal_entries {
            self.push_journal_record(rec);
        }
        self.push_u128(b.meta.branch_id.0);
        self.push_u64(b.meta.created_epoch_ms);
        self.push_str(&b.meta.node_name);
        self.push_u32(b.meta.creation);
    }
}

struct Decoder<'a> {
    buf: &'a [u8],
    pos: usize,
}

impl<'a> Decoder<'a> {
    fn new(buf: &'a [u8]) -> Self {
        Self { buf, pos: 0 }
    }
    fn finish(self) -> Result<(), StorageError> {
        if self.pos == self.buf.len() {
            Ok(())
        } else {
            Err(StorageError::CorruptData(
                "trailing bytes in grain record".into(),
            ))
        }
    }
    fn read_count(&mut self, min_size: usize, kind: &str) -> Result<usize, StorageError> {
        let count = self.read_u32()? as usize;
        if count > (self.buf.len() - self.pos) / min_size {
            return Err(StorageError::CorruptData(format!(
                "{kind} count exceeds remaining frame bytes"
            )));
        }
        Ok(count)
    }
    fn take(&mut self, n: usize) -> Result<&'a [u8], StorageError> {
        let end = self
            .pos
            .checked_add(n)
            .ok_or_else(|| StorageError::CorruptData("decode offset overflow".into()))?;
        let slice = self
            .buf
            .get(self.pos..end)
            .ok_or_else(|| StorageError::CorruptData("unexpected EOF in grain record".into()))?;
        self.pos = end;
        Ok(slice)
    }
    fn read_u8(&mut self) -> Result<u8, StorageError> {
        Ok(self.take(1)?[0])
    }
    fn read_u32(&mut self) -> Result<u32, StorageError> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into().unwrap()))
    }
    fn read_u64(&mut self) -> Result<u64, StorageError> {
        Ok(u64::from_le_bytes(self.take(8)?.try_into().unwrap()))
    }
    fn read_u128(&mut self) -> Result<u128, StorageError> {
        Ok(u128::from_le_bytes(self.take(16)?.try_into().unwrap()))
    }
    fn read_opt_u64(&mut self) -> Result<Option<u64>, StorageError> {
        match self.read_u8()? {
            0 => Ok(None),
            1 => Ok(Some(self.read_u64()?)),
            other => Err(StorageError::CorruptData(format!(
                "invalid option tag {other}"
            ))),
        }
    }
    fn read_bytes(&mut self) -> Result<Vec<u8>, StorageError> {
        let len = self.read_u32()? as usize;
        Ok(self.take(len)?.to_vec())
    }
    fn read_str(&mut self) -> Result<String, StorageError> {
        let bytes = self.read_bytes()?;
        String::from_utf8(bytes)
            .map_err(|e| StorageError::CorruptData(format!("invalid UTF-8 string: {e}")))
    }
    fn read_key(&mut self) -> Result<GrainKey, StorageError> {
        let ty = self.read_str()?;
        let id = self.read_bytes()?;
        GrainKey::from_type_str(&ty, id)
            .map_err(|e| StorageError::CorruptData(format!("invalid grain type atom: {e}")))
    }
    fn read_snapshot(&mut self) -> Result<SnapshotRecord, StorageError> {
        let epoch = self.read_u64()?;
        let last_turn_seq = self.read_u64()?;
        let schema = self.read_u32()?;
        let payload_kind = SnapshotPayloadKind::from_u8(self.read_u8()?)?;
        let bytes = self.read_bytes()?;
        let dedup_len = self.read_count(1 + 16 + 4, "snapshot dedup entry")?;
        let mut dedup_entries = Vec::with_capacity(dedup_len.min(4096));
        for _ in 0..dedup_len {
            let kind = JournalTurnKind::from_u8(self.read_u8()?)?;
            let key = DedupKey::for_turn(kind, RequestId(self.read_u128()?)).ok_or_else(|| {
                StorageError::CorruptData("snapshot dedup entry for a cast".into())
            })?;
            let reply_bytes: std::sync::Arc<[u8]> = self.read_bytes()?.into();
            dedup_entries.push(DedupEntry { key, reply_bytes });
        }
        Ok(SnapshotRecord {
            epoch,
            last_turn_seq,
            schema,
            payload_kind,
            bytes,
            dedup_entries,
        })
    }
    fn read_journal_records(&mut self) -> Result<Vec<JournalRecord>, StorageError> {
        let count = self.read_count(MIN_JOURNAL_RECORD_LEN, "journal record")?;
        let mut entries = Vec::with_capacity(count.min(4096));
        for _ in 0..count {
            entries.push(self.read_journal_record()?);
        }
        Ok(entries)
    }
    fn read_journal_record(&mut self) -> Result<JournalRecord, StorageError> {
        match self.read_u8()? {
            1 => {
                let turn_seq = self.read_u64()?;
                let schema = self.read_u32()?;
                let request_id = match self.read_u8()? {
                    0 => None,
                    1 => Some(RequestId(self.read_u128()?)),
                    other => {
                        return Err(StorageError::CorruptData(format!(
                            "invalid request_id tag {other}"
                        )));
                    }
                };
                let kind = JournalTurnKind::from_u8(self.read_u8()?)?;
                let payload = self.read_bytes()?;
                Ok(JournalRecord::TurnStart {
                    turn_seq,
                    schema,
                    request_id,
                    kind,
                    payload,
                })
            }
            2 => {
                let turn_seq = self.read_u64()?;
                let effect_idx = self.read_u32()?;
                let result_bytes = self.read_bytes()?;
                Ok(JournalRecord::EffectCompletion {
                    turn_seq,
                    effect_idx,
                    result_bytes,
                })
            }
            3 => {
                let turn_seq = self.read_u64()?;
                let reply_bytes = self.read_bytes()?;
                Ok(JournalRecord::TurnCommit {
                    turn_seq,
                    reply_bytes,
                })
            }
            4 => {
                let turn_seq = self.read_u64()?;
                let has_reply = match self.read_u8()? {
                    0 => false,
                    1 => true,
                    other => {
                        return Err(StorageError::CorruptData(format!(
                            "invalid abort reply tag {other}"
                        )));
                    }
                };
                let reply_bytes = self.read_bytes()?;
                Ok(JournalRecord::TurnAbort {
                    turn_seq,
                    reply_bytes: has_reply.then_some(reply_bytes),
                })
            }
            other => Err(StorageError::CorruptData(format!(
                "invalid journal record tag {other}"
            ))),
        }
    }
    fn read_reminder(&mut self) -> Result<ReminderRecord, StorageError> {
        let reminder_id = ReminderId(self.read_u128()?);
        let name = self.read_str()?;
        let schedule = match self.read_u8()? {
            1 => ReminderSchedule::OneShot {
                due_epoch_ms: self.read_u64()?,
            },
            2 => ReminderSchedule::Repeating {
                next_due_epoch_ms: self.read_u64()?,
                interval_ms: self.read_u64()?,
            },
            other => {
                return Err(StorageError::CorruptData(format!(
                    "invalid reminder schedule tag {other}"
                )));
            }
        };
        let payload = self.read_bytes()?;
        Ok(ReminderRecord {
            reminder_id,
            name,
            schedule,
            payload,
        })
    }
    fn read_branch(&mut self) -> Result<BranchRecord, StorageError> {
        let branch_id = BranchId(self.read_u128()?);
        let schema = self.read_u32()?;
        let snapshot = match self.read_u8()? {
            0 => None,
            1 => Some(self.read_snapshot()?),
            other => {
                return Err(StorageError::CorruptData(format!(
                    "invalid branch snapshot tag {other}"
                )));
            }
        };
        let journal_entries = self.read_journal_records()?;
        let meta = BranchMeta {
            branch_id: BranchId(self.read_u128()?),
            created_epoch_ms: self.read_u64()?,
            node_name: self.read_str()?,
            creation: self.read_u32()?,
        };
        Ok(BranchRecord {
            branch_id,
            schema,
            snapshot,
            journal_entries,
            meta,
        })
    }
}

fn encode_wal_fence_bump(key: &GrainKey, epoch: u64) -> Vec<u8> {
    let mut enc = Encoder::new();
    enc.push_u8(WalTag::FenceBump as u8);
    enc.push_key(key);
    enc.push_u64(epoch);
    enc.0
}

fn encode_wal_journal_append(key: &GrainKey, epoch: u64, records: &[JournalRecord]) -> Vec<u8> {
    let mut enc = Encoder::new();
    enc.push_u8(WalTag::JournalAppend as u8);
    enc.push_key(key);
    enc.push_u64(epoch);
    enc.push_u32(records.len() as u32);
    for rec in records {
        enc.push_journal_record(rec);
    }
    enc.0
}

fn replace_snapshot(
    rec: &mut GrainRecordState,
    key_len: usize,
    snapshot: &SnapshotRecord,
    prune_through: u64,
) -> u64 {
    let pruned = rec
        .journal
        .partition_point(|entry| entry.turn_seq() <= prune_through);
    let mut superseded = snapshot_frame_len(key_len, rec.snapshot.as_ref())
        + rec.journal[..pruned]
            .iter()
            .map(journal_record_len)
            .sum::<u64>();
    if pruned != 0 && pruned == rec.journal.len() {
        superseded += journal_frame_header_len(key_len);
    }
    rec.apply_put_snapshot(snapshot, prune_through);
    superseded
}

/// Apply a journal replacement and return the bytes of the records it supersedes.
fn replace_journal(
    rec: &mut GrainRecordState,
    key_len: usize,
    snapshot: Option<&SnapshotRecord>,
    journal: &[JournalRecord],
) -> u64 {
    let mut superseded = rec.journal.iter().map(journal_record_len).sum::<u64>();
    if !rec.journal.is_empty() {
        superseded += journal_frame_header_len(key_len);
    }
    if snapshot.is_some() {
        superseded += snapshot_frame_len(key_len, rec.snapshot.as_ref());
    }
    rec.apply_journal_replace(snapshot, journal);
    superseded
}

// Size of a journal frame before its records.
fn journal_frame_header_len(key_len: usize) -> u64 {
    (WAL_HEADER_LEN + 1 + 2 * 4 + key_len + 8 + 4) as u64
}

fn journal_record_len(record: &JournalRecord) -> u64 {
    (MIN_JOURNAL_RECORD_LEN
        + match record {
            JournalRecord::TurnStart {
                request_id,
                payload,
                ..
            } => 4 + 1 + usize::from(request_id.is_some()) * 16 + 1 + payload.len(),
            JournalRecord::EffectCompletion { result_bytes, .. } => 4 + result_bytes.len(),
            JournalRecord::TurnCommit { reply_bytes, .. } => reply_bytes.len(),
            JournalRecord::TurnAbort { reply_bytes, .. } => {
                1 + reply_bytes.as_ref().map_or(0, Vec::len)
            }
        }) as u64
}

fn snapshot_frame_len(key_len: usize, snapshot: Option<&SnapshotRecord>) -> u64 {
    snapshot.map_or(0, |s| {
        // Frame header, tag, key lengths, fence and prune, then snapshot fields.
        let fixed_len = WAL_HEADER_LEN + 1 + 2 * 4 + 2 * 8 + 2 * 8 + 4 + 1 + 2 * 4;
        let dedup_len: usize = s
            .dedup_entries
            .iter()
            .map(|entry| 16 + 4 + entry.reply_bytes.len())
            .sum();
        (fixed_len + key_len + s.bytes.len() + dedup_len) as u64
    })
}

fn encode_wal_snapshot(
    key: &GrainKey,
    epoch: u64,
    snapshot: &SnapshotRecord,
    prune_through: u64,
) -> Vec<u8> {
    let mut enc = Encoder::new();
    enc.push_u8(WalTag::SnapshotPut as u8);
    enc.push_key(key);
    enc.push_u64(epoch);
    enc.push_u64(prune_through);
    enc.push_snapshot(snapshot);
    enc.0
}

fn encode_wal_journal_replace(
    key: &GrainKey,
    epoch: u64,
    snapshot: Option<&SnapshotRecord>,
    journal: &[JournalRecord],
) -> Vec<u8> {
    let mut enc = Encoder::new();
    enc.push_u8(WalTag::JournalReplace as u8);
    enc.push_key(key);
    enc.push_u64(epoch);
    match snapshot {
        Some(snap) => {
            enc.push_u8(1);
            enc.push_snapshot(snap);
        }
        None => enc.push_u8(0),
    }
    enc.push_u32(journal.len() as u32);
    for rec in journal {
        enc.push_journal_record(rec);
    }
    enc.0
}

fn encode_wal_reminder_put(key: &GrainKey, epoch: u64, reminder: &ReminderRecord) -> Vec<u8> {
    let mut enc = Encoder::new();
    enc.push_u8(WalTag::ReminderPut as u8);
    enc.push_key(key);
    enc.push_u64(epoch);
    enc.push_reminder(reminder);
    enc.0
}

fn encode_wal_reminder_ack(
    key: &GrainKey,
    epoch: u64,
    reminder_id: ReminderId,
    next_due_ms: Option<u64>,
) -> Vec<u8> {
    let mut enc = Encoder::new();
    enc.push_u8(WalTag::ReminderAck as u8);
    enc.push_key(key);
    enc.push_u64(epoch);
    enc.push_u128(reminder_id.0);
    match next_due_ms {
        Some(v) => {
            enc.push_u8(1);
            enc.push_u64(v);
        }
        None => enc.push_u8(0),
    }
    enc.0
}

fn encode_wal_branch_put(key: &GrainKey, branch: &BranchRecord) -> Vec<u8> {
    let mut enc = Encoder::new();
    enc.push_u8(WalTag::BranchPut as u8);
    enc.push_key(key);
    enc.push_branch(branch);
    enc.0
}

/// A branch merge: the optional merged snapshot, then the branch IDs it deletes and seals.
/// Compaction rewrites each record's sealed IDs as a merge without a snapshot.
fn encode_wal_branch_merge(
    key: &GrainKey,
    epoch: u64,
    snapshot: Option<(&SnapshotRecord, u64)>,
    ids: &[BranchId],
) -> Vec<u8> {
    let mut enc = Encoder::new();
    enc.push_u8(WalTag::BranchMerge as u8);
    enc.push_key(key);
    enc.push_u64(epoch);
    match snapshot {
        Some((snap, prune_through)) => {
            enc.push_u8(1);
            enc.push_u64(prune_through);
            enc.push_snapshot(snap);
        }
        None => enc.push_u8(0),
    }
    enc.push_u64(ids.len() as u64);
    for id in ids {
        enc.push_u128(id.0);
    }
    enc.0
}

fn encode_wal_grain_purge(key: &GrainKey, epoch: u64) -> Vec<u8> {
    let mut enc = Encoder::new();
    enc.push_u8(WalTag::GrainPurge as u8);
    enc.push_key(key);
    enc.push_u64(epoch);
    enc.0
}

fn purged_record_bytes(rec: &GrainRecordState, key_len: usize) -> u64 {
    let mut bytes = snapshot_frame_len(key_len, rec.snapshot.as_ref())
        + rec.journal.iter().map(journal_record_len).sum::<u64>();
    if !rec.journal.is_empty() {
        bytes += journal_frame_header_len(key_len);
    }
    for rem in rec.reminders.values() {
        bytes += (WAL_HEADER_LEN + 32 + key_len + rem.name.len() + rem.payload.len()) as u64;
    }
    bytes
}

/// Creates `path` and any missing parents as owner-only (`0o700` on Unix).
fn create_owner_dir_all(path: &Path) -> std::io::Result<()> {
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.create(path)
}

/// [`OpenOptions`] that create a new file as owner-only (`0o600` on Unix).
fn owner_only_options() -> OpenOptions {
    let mut options = OpenOptions::new();
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options
}

#[cfg(unix)]
fn set_owner_dir_permissions(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o700));
}

#[cfg(not(unix))]
fn set_owner_dir_permissions(_path: &Path) {}

#[cfg(unix)]
fn set_owner_file_permissions(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
}

#[cfg(not(unix))]
fn set_owner_file_permissions(_path: &Path) {}

#[cfg(all(test, unix))]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use super::{create_owner_dir_all, owner_only_options};

    fn mode(path: &std::path::Path) -> u32 {
        std::fs::metadata(path)
            .expect("metadata")
            .permissions()
            .mode()
            & 0o777
    }

    #[test]
    fn store_paths_are_owner_only_from_creation() {
        let base = std::env::temp_dir().join(format!("fs_wal_modes_{}", std::process::id()));
        let nested = base.join("root").join("shard_00");
        create_owner_dir_all(&nested).expect("create dirs");
        let file = nested.join("wal.log");
        owner_only_options()
            .create(true)
            .append(true)
            .open(&file)
            .expect("create file");
        let modes = [mode(&base.join("root")), mode(&nested), mode(&file)];
        std::fs::remove_dir_all(&base).expect("clean up");
        assert_eq!(modes[0] & 0o077, 0, "root dir {:o}", modes[0]);
        assert_eq!(modes[1] & 0o077, 0, "shard dir {:o}", modes[1]);
        assert_eq!(modes[2] & 0o077, 0, "WAL file {:o}", modes[2]);
    }
}
