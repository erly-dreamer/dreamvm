//! Pure-Rust persistent sharded CRC32-framed WAL + atomic snapshot [`GrainStorageAdapter`].

use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use erly_symbols::Atom;

use super::dedup::DedupEntry;
use super::storage::{
    BranchMeta, BranchRecord, GrainRecordState, GrainStorageAdapter, JournalRecord,
    JournalTurnKind, ListKeysPage, LoadedGrainRecord, ReminderRecord, ReminderSchedule,
    SnapshotPayloadKind, SnapshotRecord,
};
use super::store_mem::CachePadded;
use super::types::{BranchId, GrainKey, ReminderId, RequestId, StorageError};

pub const FS_WAL_SHARDS: usize = 64;
const WAL_MAGIC: [u8; 4] = *b"GWAL";
const SNAP_MAGIC: [u8; 4] = *b"GSNP";
const WAL_HEADER_LEN: usize = 12; // 4B magic + 4B payload len + 4B crc32
const MAX_FRAME_LEN: usize = 64 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
enum WalTag {
    FenceBump = 1,
    JournalAppend = 2,
    JournalPrune = 3,
    ReminderPut = 4,
    ReminderAck = 5,
    BranchPut = 6,
    BranchDelete = 7,
}

impl WalTag {
    fn from_u8(tag: u8) -> Result<Self, StorageError> {
        match tag {
            1 => Ok(Self::FenceBump),
            2 => Ok(Self::JournalAppend),
            3 => Ok(Self::JournalPrune),
            4 => Ok(Self::ReminderPut),
            5 => Ok(Self::ReminderAck),
            6 => Ok(Self::BranchPut),
            7 => Ok(Self::BranchDelete),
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
}

/// Configuration for [`FsWalGrainStore`].
#[derive(Clone, Debug)]
pub struct FsWalConfig {
    /// Number of pruned journal records before automatic WAL compaction runs.
    /// Defaults to `1` so every snapshot prune keeps WAL segments compact.
    pub compact_pruned_threshold: usize,
    /// Whether each WAL append and snapshot calls `sync_all`.
    pub fsync_on_write: bool,
}

impl Default for FsWalConfig {
    fn default() -> Self {
        Self {
            compact_pruned_threshold: 1,
            fsync_on_write: true,
        }
    }
}

/// Pure-Rust persistent sharded WAL + atomic snapshot [`GrainStorageAdapter`].
///
/// Uses `64` lock-striped shards, CRC32-framed append-only WAL segments (`GWAL`),
/// torn-tail truncation/recovery on startup, and atomic `.tmp` + `sync_all` + `rename`
/// snapshot persistence (`GSNP`) with WAL compaction on journal prune.
#[derive(Debug)]
pub struct FsWalGrainStore {
    root: PathBuf,
    config: FsWalConfig,
    shards: Box<[CachePadded<Mutex<FsShardState>>]>,
}

impl FsWalGrainStore {
    /// Open or initialize a persistent [`FsWalGrainStore`] rooted at `root`.
    pub fn open(root: impl AsRef<Path>) -> Result<Self, StorageError> {
        Self::open_with_config(root, FsWalConfig::default())
    }

    /// Open or initialize a persistent [`FsWalGrainStore`] with custom durability/compaction settings.
    pub fn open_with_config(
        root: impl AsRef<Path>,
        config: FsWalConfig,
    ) -> Result<Self, StorageError> {
        let root = root.as_ref().to_path_buf();
        fs::create_dir_all(&root).map_err(io_err)?;

        let mut shards = Vec::with_capacity(FS_WAL_SHARDS);
        for shard_idx in 0..FS_WAL_SHARDS {
            let shard_dir = root.join(format!("shard_{shard_idx:02}"));
            fs::create_dir_all(&shard_dir).map_err(io_err)?;
            let wal_path = shard_dir.join("wal.log");
            let mut records = BTreeMap::new();
            load_shard_snapshots(&shard_dir, &mut records)?;
            recover_shard_wal(&wal_path, &mut records)?;
            shards.push(CachePadded(Mutex::new(FsShardState {
                shard_dir,
                wal_path,
                records,
            })));
        }

        Ok(Self {
            root,
            config,
            shards: shards.into_boxed_slice(),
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

    fn append_wal_frame(&self, shard: &FsShardState, payload: &[u8]) -> Result<(), StorageError> {
        let frame = encode_framed(&WAL_MAGIC, payload)?;
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&shard.wal_path)
            .map_err(io_err)?;
        file.write_all(&frame).map_err(io_err)?;
        if self.config.fsync_on_write {
            file.sync_all().map_err(io_err)?;
        }
        Ok(())
    }

    fn compact_shard_wal(&self, shard: &FsShardState) -> Result<(), StorageError> {
        let tmp_path = shard.shard_dir.join("wal.log.tmp");
        {
            let mut file = OpenOptions::new()
                .create(true)
                .write(true)
                .truncate(true)
                .open(&tmp_path)
                .map_err(io_err)?;

            for (key, state) in &shard.records {
                if state.max_epoch > 0 {
                    let payload = encode_wal_fence_bump(key, state.max_epoch);
                    file.write_all(&encode_framed(&WAL_MAGIC, &payload)?)
                        .map_err(io_err)?;
                }
                if !state.journal.is_empty() {
                    let payload = encode_wal_journal_append(key, state.max_epoch, &state.journal);
                    file.write_all(&encode_framed(&WAL_MAGIC, &payload)?)
                        .map_err(io_err)?;
                }
                for rem in state.reminders.values() {
                    let payload = encode_wal_reminder_put(key, state.max_epoch, rem);
                    file.write_all(&encode_framed(&WAL_MAGIC, &payload)?)
                        .map_err(io_err)?;
                }
                for branch in state.branches.values() {
                    let payload = encode_wal_branch_put(key, branch);
                    file.write_all(&encode_framed(&WAL_MAGIC, &payload)?)
                        .map_err(io_err)?;
                }
            }

            if self.config.fsync_on_write {
                file.sync_all().map_err(io_err)?;
            }
        }
        fs::rename(&tmp_path, &shard.wal_path).map_err(io_err)?;
        if self.config.fsync_on_write {
            sync_dir(&shard.shard_dir)?;
        }
        Ok(())
    }

    fn write_snapshot_atomic(
        &self,
        shard: &FsShardState,
        key: &GrainKey,
        snapshot: &SnapshotRecord,
    ) -> Result<(), StorageError> {
        let stem = snapshot_file_stem(key);
        let tmp_path = shard.shard_dir.join(format!("{stem}.snap.tmp"));
        let final_path = shard.shard_dir.join(format!("{stem}.snap"));
        let payload = encode_snapshot_file_payload(key, snapshot);
        let framed = encode_framed(&SNAP_MAGIC, &payload)?;
        {
            let mut file = OpenOptions::new()
                .create(true)
                .write(true)
                .truncate(true)
                .open(&tmp_path)
                .map_err(io_err)?;
            file.write_all(&framed).map_err(io_err)?;
            if self.config.fsync_on_write {
                file.sync_all().map_err(io_err)?;
            }
        }
        fs::rename(&tmp_path, &final_path).map_err(io_err)?;
        if self.config.fsync_on_write {
            sync_dir(&shard.shard_dir)?;
        }
        Ok(())
    }
}

impl GrainStorageAdapter for FsWalGrainStore {
    fn fence_bump_and_load(
        &self,
        key: &GrainKey,
        min_next_epoch: u64,
    ) -> Result<LoadedGrainRecord, StorageError> {
        let idx = key.shard_index(self.shards.len());
        let mut shard = self.shards[idx].0.lock().expect("fs wal shard poisoned");
        let next_epoch = {
            let cur = shard.records.get(key).map_or(0, |r| r.max_epoch);
            cur.saturating_add(1).max(min_next_epoch).max(1)
        };
        let payload = encode_wal_fence_bump(key, next_epoch);
        self.append_wal_frame(&shard, &payload)?;
        let rec = shard.records.entry(key.clone()).or_default();
        Ok(rec.fence_bump_and_load(min_next_epoch))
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
        {
            let rec = shard.records.entry(key.clone()).or_default();
            rec.check_epoch(epoch)?;
        }
        self.write_snapshot_atomic(&shard, key, snapshot)?;
        let prune_payload = encode_wal_journal_prune(key, epoch, prune_journal_through);
        self.append_wal_frame(&shard, &prune_payload)?;

        let pruned = {
            let rec = shard.records.entry(key.clone()).or_default();
            rec.apply_put_snapshot(epoch, snapshot, prune_journal_through)?
        };
        if pruned >= self.config.compact_pruned_threshold {
            self.compact_shard_wal(&shard)?;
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
        let rec_clone = {
            let rec = shard.records.entry(key.clone()).or_default();
            let mut candidate = rec.clone();
            candidate.apply_append_journal(epoch, records)?;
            candidate
        };
        if !records.is_empty() {
            let payload = encode_wal_journal_append(key, epoch, records);
            self.append_wal_frame(&shard, &payload)?;
        }
        shard.records.insert(key.clone(), rec_clone);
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
        {
            let rec = shard.records.entry(key.clone()).or_default();
            rec.check_epoch(epoch)?;
        }
        let payload = encode_wal_reminder_put(key, epoch, reminder);
        self.append_wal_frame(&shard, &payload)?;
        let rec = shard.records.entry(key.clone()).or_default();
        rec.apply_put_reminder(epoch, reminder)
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
        {
            let rec = shard.records.entry(key.clone()).or_default();
            rec.check_epoch(epoch)?;
        }
        let payload = encode_wal_reminder_ack(key, epoch, reminder_id, next_due_ms);
        self.append_wal_frame(&shard, &payload)?;
        let rec = shard.records.entry(key.clone()).or_default();
        rec.apply_ack_or_advance_reminder(epoch, reminder_id, next_due_ms)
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
        let payload = encode_wal_branch_put(key, branch);
        self.append_wal_frame(&shard, &payload)?;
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

    fn delete_branch(&self, key: &GrainKey, branch_id: BranchId) -> Result<bool, StorageError> {
        let idx = key.shard_index(self.shards.len());
        let mut shard = self.shards[idx].0.lock().expect("fs wal shard poisoned");
        let existed = shard
            .records
            .get(key)
            .is_some_and(|rec| rec.branches.contains_key(&branch_id));
        if existed {
            let payload = encode_wal_branch_delete(key, branch_id);
            self.append_wal_frame(&shard, &payload)?;
            if let Some(rec) = shard.records.get_mut(key) {
                rec.branches.remove(&branch_id);
            }
        }
        Ok(existed)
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

fn io_err(err: std::io::Error) -> StorageError {
    StorageError::Io(err.to_string())
}

fn sync_dir(dir: &Path) -> Result<(), StorageError> {
    if let Ok(handle) = File::open(dir) {
        let _ = handle.sync_all();
    }
    Ok(())
}

fn snapshot_file_stem(key: &GrainKey) -> String {
    let mut hasher = crc32fast::Hasher::new();
    hasher.update(key.grain_type.as_str().as_bytes());
    hasher.update(&[0xff]);
    hasher.update(&key.grain_id);
    format!("g_{:016x}_{:08x}", key.stable_hash(), hasher.finalize())
}

fn encode_framed(magic: &[u8; 4], payload: &[u8]) -> Result<Vec<u8>, StorageError> {
    if payload.len() > MAX_FRAME_LEN {
        return Err(StorageError::CorruptData(format!(
            "frame payload {} exceeds MAX_FRAME_LEN",
            payload.len()
        )));
    }
    let len = payload.len() as u32;
    let crc = crc32fast::hash(payload);
    let mut out = Vec::with_capacity(WAL_HEADER_LEN + payload.len());
    out.extend_from_slice(magic);
    out.extend_from_slice(&len.to_le_bytes());
    out.extend_from_slice(&crc.to_le_bytes());
    out.extend_from_slice(payload);
    Ok(out)
}

fn load_shard_snapshots(
    shard_dir: &Path,
    records: &mut BTreeMap<GrainKey, GrainRecordState>,
) -> Result<(), StorageError> {
    for entry in fs::read_dir(shard_dir).map_err(io_err)? {
        let entry = entry.map_err(io_err)?;
        let path = entry.path();
        if path.extension().and_then(|s| s.to_str()) == Some("tmp") {
            let _ = fs::remove_file(&path);
            continue;
        }
        if path.extension().and_then(|s| s.to_str()) != Some("snap") {
            continue;
        }
        let bytes = fs::read(&path).map_err(io_err)?;
        if bytes.len() < WAL_HEADER_LEN {
            return Err(StorageError::CorruptData(format!(
                "truncated snapshot header in {}",
                path.display()
            )));
        }
        if bytes[..4] != SNAP_MAGIC {
            return Err(StorageError::CorruptData(format!(
                "bad snapshot magic in {}",
                path.display()
            )));
        }
        let len = u32::from_le_bytes(bytes[4..8].try_into().unwrap()) as usize;
        let expected_crc = u32::from_le_bytes(bytes[8..12].try_into().unwrap());
        if len > MAX_FRAME_LEN || bytes.len() != WAL_HEADER_LEN + len {
            return Err(StorageError::CorruptData(format!(
                "invalid snapshot frame length in {}",
                path.display()
            )));
        }
        let payload = &bytes[WAL_HEADER_LEN..WAL_HEADER_LEN + len];
        if crc32fast::hash(payload) != expected_crc {
            return Err(StorageError::CorruptData(format!(
                "snapshot CRC32 mismatch in {}",
                path.display()
            )));
        }
        let mut dec = Decoder::new(payload);
        let key = dec.read_key()?;
        let snap = dec.read_snapshot()?;
        let rec = records.entry(key).or_default();
        rec.max_epoch = rec.max_epoch.max(snap.epoch);
        rec.snapshot = Some(snap);
    }
    Ok(())
}

fn recover_shard_wal(
    wal_path: &Path,
    records: &mut BTreeMap<GrainKey, GrainRecordState>,
) -> Result<(), StorageError> {
    let mut file = match OpenOptions::new().read(true).write(true).open(wal_path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(io_err(e)),
    };

    let mut raw = Vec::new();
    file.read_to_end(&mut raw).map_err(io_err)?;
    let mut offset = 0usize;
    let mut truncate_to: Option<u64> = None;

    while offset < raw.len() {
        let remaining = raw.len() - offset;
        if remaining < WAL_HEADER_LEN {
            // Torn header at tail of WAL after crash: truncate cleanly back to last valid frame.
            truncate_to = Some(offset as u64);
            break;
        }
        if raw[offset..offset + 4] != WAL_MAGIC {
            if raw[offset..].iter().all(|&b| b == 0) {
                truncate_to = Some(offset as u64);
                break;
            }
            return Err(StorageError::CorruptData(format!(
                "bad WAL magic at offset {offset} in {}",
                wal_path.display()
            )));
        }
        let len = u32::from_le_bytes(raw[offset + 4..offset + 8].try_into().unwrap()) as usize;
        let expected_crc = u32::from_le_bytes(raw[offset + 8..offset + 12].try_into().unwrap());
        if len > MAX_FRAME_LEN {
            return Err(StorageError::CorruptData(format!(
                "WAL frame length {len} exceeds MAX_FRAME_LEN at offset {offset} in {}",
                wal_path.display()
            )));
        }
        if remaining < WAL_HEADER_LEN + len {
            // Torn payload at tail of WAL: truncate back to `offset`.
            truncate_to = Some(offset as u64);
            break;
        }
        let payload_end = offset + WAL_HEADER_LEN + len;
        let payload = &raw[offset + WAL_HEADER_LEN..payload_end];
        if crc32fast::hash(payload) != expected_crc {
            if payload_end == raw.len() || raw[payload_end..].iter().all(|&b| b == 0) {
                // Torn/partial final frame write causing CRC mismatch: truncate back to `offset`.
                truncate_to = Some(offset as u64);
                break;
            }
            return Err(StorageError::CorruptData(format!(
                "mid-file WAL CRC32 mismatch at offset {offset} in {}",
                wal_path.display()
            )));
        }
        apply_wal_payload(payload, records)?;
        offset = payload_end;
    }

    if let Some(valid_len) = truncate_to {
        file.set_len(valid_len).map_err(io_err)?;
        file.seek(SeekFrom::End(0)).map_err(io_err)?;
        file.sync_all().map_err(io_err)?;
    }

    Ok(())
}

fn apply_wal_payload(
    payload: &[u8],
    records: &mut BTreeMap<GrainKey, GrainRecordState>,
) -> Result<(), StorageError> {
    let mut dec = Decoder::new(payload);
    let tag = WalTag::from_u8(dec.read_u8()?)?;
    let key = dec.read_key()?;
    let rec = records.entry(key).or_default();
    match tag {
        WalTag::FenceBump => {
            let epoch = dec.read_u64()?;
            rec.max_epoch = rec.max_epoch.max(epoch);
        }
        WalTag::JournalAppend => {
            let epoch = dec.read_u64()?;
            let count = dec.read_u32()? as usize;
            let mut entries = Vec::with_capacity(count);
            for _ in 0..count {
                entries.push(dec.read_journal_record()?);
            }
            if epoch == 0 {
                return Err(StorageError::CorruptData(
                    "WAL JournalAppend with epoch 0".into(),
                ));
            }
            if rec.max_epoch == 0 {
                rec.max_epoch = epoch;
            }
            if epoch <= rec.max_epoch {
                let tail_cursor = rec
                    .journal
                    .last()
                    .map(|entry| (entry.turn_seq(), entry.step_order()))
                    .or_else(|| rec.snapshot.as_ref().map(|s| (s.last_turn_seq, u32::MAX)));
                let first_newer = match tail_cursor {
                    Some(cursor) => entries
                        .iter()
                        .position(|entry| (entry.turn_seq(), entry.step_order()) > cursor)
                        .unwrap_or(entries.len()),
                    None => 0,
                };
                if first_newer < entries.len() {
                    rec.apply_append_journal(rec.max_epoch, &entries[first_newer..])?;
                }
            }
        }
        WalTag::JournalPrune => {
            let epoch = dec.read_u64()?;
            let prune_through = dec.read_u64()?;
            if epoch <= rec.max_epoch {
                rec.journal.retain(|entry| entry.turn_seq() > prune_through);
            }
        }
        WalTag::ReminderPut => {
            let epoch = dec.read_u64()?;
            let reminder = dec.read_reminder()?;
            if epoch > 0 && epoch <= rec.max_epoch {
                rec.apply_put_reminder(rec.max_epoch, &reminder)?;
            }
        }
        WalTag::ReminderAck => {
            let epoch = dec.read_u64()?;
            let reminder_id = ReminderId(dec.read_u128()?);
            let next_due_ms = dec.read_opt_u64()?;
            if epoch > 0 && epoch <= rec.max_epoch {
                let _ =
                    rec.apply_ack_or_advance_reminder(rec.max_epoch, reminder_id, next_due_ms)?;
            }
        }
        WalTag::BranchPut => {
            let branch = dec.read_branch()?;
            rec.branches.insert(branch.branch_id, branch);
        }
        WalTag::BranchDelete => {
            let branch_id = BranchId(dec.read_u128()?);
            rec.branches.remove(&branch_id);
        }
    }
    Ok(())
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
            self.push_u128(d.request_id.0);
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
        let dedup_len = self.read_u32()? as usize;
        let mut dedup_entries = Vec::with_capacity(dedup_len.min(4096));
        for _ in 0..dedup_len {
            let request_id = RequestId(self.read_u128()?);
            let reply_bytes: std::sync::Arc<[u8]> = self.read_bytes()?.into();
            dedup_entries.push(DedupEntry {
                request_id,
                reply_bytes,
            });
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
        let jlen = self.read_u32()? as usize;
        let mut journal_entries = Vec::with_capacity(jlen.min(4096));
        for _ in 0..jlen {
            journal_entries.push(self.read_journal_record()?);
        }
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

fn encode_snapshot_file_payload(key: &GrainKey, snapshot: &SnapshotRecord) -> Vec<u8> {
    let mut enc = Encoder::new();
    enc.push_key(key);
    enc.push_snapshot(snapshot);
    enc.0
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

fn encode_wal_journal_prune(key: &GrainKey, epoch: u64, prune_through: u64) -> Vec<u8> {
    let mut enc = Encoder::new();
    enc.push_u8(WalTag::JournalPrune as u8);
    enc.push_key(key);
    enc.push_u64(epoch);
    enc.push_u64(prune_through);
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

fn encode_wal_branch_delete(key: &GrainKey, branch_id: BranchId) -> Vec<u8> {
    let mut enc = Encoder::new();
    enc.push_u8(WalTag::BranchDelete as u8);
    enc.push_key(key);
    enc.push_u128(branch_id.0);
    enc.0
}
