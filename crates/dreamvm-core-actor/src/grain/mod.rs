//! Runtime- and transport-agnostic Virtual Actor ("Grain") core substrate.
//!
//! Operates strictly under `#![forbid(unsafe_code)]` with zero `tokio`, zero `.beam`,
//! and zero C dependencies.

pub mod arbiter;
pub mod dedup;
pub mod directory;
pub mod handoff;
pub mod reentrancy;
pub mod reminders;
pub mod replay;
pub mod storage;
pub mod store_fs_wal;
pub mod store_mem;
pub mod types;

pub use arbiter::{
    ActivationPermit, ActivationSemaphore, ArbiterActivationResult, ArbiterShard, QuorumLease,
    StatelessWorkerPool,
};
pub use dedup::{DedupAdmission, DedupEntry, DedupKey, InFlightDedup, RequestDedupRing};
pub use directory::{DIRECTORY_SHARDS, GrainDirectory, GrainResidence};
pub use handoff::{ForwarderReply, ForwardingBuffer, HandoffTargetBuffer, PassivationOutcome};
pub use reentrancy::ReentrancyGate;
pub use reminders::{DueReminder, ReminderScheduler, reminder_occurrence_id};
pub use replay::{
    JournalReplayCursor, RecordedEffect, RehydratedGrain, ReplayTurn, build_snapshot_record,
    filter_should_journal, wake_with_schema_upcast,
};
pub use storage::{
    BranchMeta, BranchRecord, GrainStorageAdapter, JournalRecord, JournalTurnKind, ListKeysPage,
    LoadedGrainRecord, ReminderRecord, ReminderSchedule, SnapshotPayloadKind, SnapshotRecord,
    StoreId,
};
pub use store_fs_wal::{FS_WAL_SHARDS, FsWalConfig, FsWalGrainStore};
pub use store_mem::{FaultAction, FaultOp, IN_MEMORY_SHARDS, InMemoryGrainStore, MemFaultInjector};
pub use types::{
    ActivationMode, BranchId, ChainId, DEFAULT_DEDUP_CAPACITY, DEFAULT_DRAIN_WINDOW,
    DEFAULT_LEASE_TTL, DEFAULT_MAX_CONCURRENT_ACTIVATIONS,
    DEFAULT_MAX_JOURNAL_ENTRIES_BEFORE_SNAPSHOT, DurabilityMode, GrainEpoch, GrainError, GrainKey,
    GrainOptions, JournalFilter, PartitionPolicy, ReconcileRefusal, ReentrancyPolicy, ReminderId,
    RequestId, StaleEpoch, StorageError,
};
