//! Runtime- and transport-agnostic Virtual Actor ("Grain") core substrate.
//!
//! The modules here are the runtime-neutral state machines and contracts an
//! application composes grains from: identity, options and errors
//! ([`types`]), admission and activation ([`arbiter`], [`reentrancy`]), the
//! residence directory cache ([`directory`]), durable effects with replay and
//! idempotency ([`replay`], [`dedup`]), reminders ([`reminders`]), passivation
//! and handoff ([`handoff`]), the storage contract ([`storage`]), and the two
//! selected store adapters ([`store_mem`], [`store_fs_wal`]). Applications do
//! not drive these directly: the `dreamvm` SDK's `GrainHost` (`dreamvm::grain`)
//! owns scheduling and transport and calls into this core, whose entry is
//! feature-gated by `native-processes`. The filesystem adapter performs real
//! directory and file I/O in its ordinary open, append, and compaction paths.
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
    ActivationSemaphore, ArbiterActivationResult, ArbiterShard, OwnedActivationPermit,
    PublishedClusterView, QuorumLease, SharedClusterView, StatelessWorkerPool,
};
pub use dedup::{
    DedupAdmission, DedupEntry, DedupKey, InFlightDedup, MAX_COALESCED_WAITERS, RequestDedupRing,
};
pub use directory::{DIRECTORY_SHARDS, GrainDirectory, GrainResidence};
pub use handoff::{ForwarderReply, ForwardingBuffer, HandoffTargetBuffer, PassivationOutcome};
pub use reentrancy::ReentrancyGate;
pub use reminders::{
    DueReminder, PreparedReminderAck, ReminderLeaseToken, ReminderScheduler, reminder_occurrence_id,
};
pub use replay::{
    EffectStep, JournalReplayCursor, LiveEffect, RecordedEffect, RehydratedGrain, ReplayTurn,
    build_snapshot_record, filter_should_journal, wake_with_schema_upcast,
};
pub use storage::{
    BranchMeta, BranchRecord, CancelReceipt, GrainStorageAdapter, IntoGrainStore, JournalRecord,
    JournalTurnKind, ListKeysPage, LoadedGrainRecord, ReminderRecord, ReminderSchedule,
    RewriteLoadOutcome, SnapshotPayloadKind, SnapshotRecord, StoreId, checked_effect_ordinal,
};
pub use store_fs_wal::{FS_WAL_SHARDS, FsWalConfig, FsWalGrainStore};
pub use store_mem::{FaultAction, FaultOp, IN_MEMORY_SHARDS, InMemoryGrainStore, MemFaultInjector};
pub use types::{
    ActivationMode, BranchId, ChainId, DEFAULT_DEDUP_CAPACITY, DEFAULT_DRAIN_WINDOW,
    DEFAULT_LEASE_TTL, DEFAULT_MAX_CONCURRENT_ACTIVATIONS,
    DEFAULT_MAX_JOURNAL_ENTRIES_BEFORE_SNAPSHOT, DEFAULT_MAX_QUEUED_REQUESTS, DurabilityMode,
    GrainEpoch, GrainError, GrainKey, GrainOptions, JournalFilter, MIN_LEASE_TTL, PartitionPolicy,
    ReconcileRefusal, ReentrancyPolicy, ReminderId, RequestId, StaleEpoch, StorageError,
};
