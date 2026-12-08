//! Core identity, option, monotonic epoch, and error types for virtual actors ("grains").

use core::fmt;
use core::time::Duration;

use erly_symbols::{Atom, AtomError, NodeName};

/// Default bounded concurrent activations per node for `ActivationMode::Single`.
pub const DEFAULT_MAX_CONCURRENT_ACTIVATIONS: u32 = 256;

/// Default quorum lease TTL for `PartitionPolicy::Consistency`.
pub const DEFAULT_LEASE_TTL: Duration = Duration::from_secs(5);

/// Shortest lease a node can keep renewed. A shorter `lease_ttl` counts as this one.
pub const MIN_LEASE_TTL: Duration = Duration::from_millis(30);

/// Default drain window for post-passivation forwarding stubs.
pub const DEFAULT_DRAIN_WINDOW: Duration = Duration::from_secs(2);

/// Default bounded `RequestId` deduplication ring capacity.
pub const DEFAULT_DEDUP_CAPACITY: usize = 256;

/// Default journal record count before `DurabilityMode::Journal` automatically compacts a snapshot.
pub const DEFAULT_MAX_JOURNAL_ENTRIES_BEFORE_SNAPSHOT: usize = 512;

/// Default bound on the requests one activation holds, waiting or running.
pub const DEFAULT_MAX_QUEUED_REQUESTS: usize = 8192;

/// Identity key for a virtual actor (`{GrainType, GrainId}`).
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct GrainKey {
    /// Registered grain type name.
    pub grain_type: Atom,
    /// Arbitrary binary, UTF-8, or ETF-encoded instance identifier.
    pub grain_id: Box<[u8]>,
}

impl GrainKey {
    /// Construct a [`GrainKey`] from an interned [`Atom`] type and raw identifier bytes.
    #[must_use]
    pub fn new(grain_type: Atom, grain_id: impl Into<Box<[u8]>>) -> Self {
        Self {
            grain_type,
            grain_id: grain_id.into(),
        }
    }

    /// Construct a [`GrainKey`] by validating and parsing `grain_type`.
    ///
    /// # Errors
    ///
    /// # Errors
    ///
    /// Returns [`AtomError::TooLong`] when `grain_type` exceeds OTP's
    /// 255-Unicode-character atom cap (`grain_type` is already valid UTF-8).
    pub fn from_type_str(grain_type: &str, grain_id: impl AsRef<[u8]>) -> Result<Self, AtomError> {
        Ok(Self {
            grain_type: Atom::from_utf8(grain_type.as_bytes())?,
            grain_id: grain_id.as_ref().to_vec().into_boxed_slice(),
        })
    }

    /// Construct a [`GrainKey`] from a static compile-time-known grain type name.
    ///
    /// # Panics
    ///
    /// Panics if `grain_type` exceeds OTP's 255-Unicode-character atom cap,
    /// via [`Atom::from_static`].
    #[must_use]
    pub fn from_static(grain_type: &'static str, grain_id: impl AsRef<[u8]>) -> Self {
        Self {
            grain_type: Atom::from_static(grain_type),
            grain_id: grain_id.as_ref().to_vec().into_boxed_slice(),
        }
    }

    /// Deterministic 64-bit FNV-1a hash used for lock striping and shard placement.
    #[must_use]
    pub fn stable_hash(&self) -> u64 {
        const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
        const FNV_PRIME: u64 = 0x0100_0000_01b3;
        let mut h = FNV_OFFSET;
        for &b in self.grain_type.as_str().as_bytes() {
            h ^= u64::from(b);
            h = h.wrapping_mul(FNV_PRIME);
        }
        h ^= 0xff;
        h = h.wrapping_mul(FNV_PRIME);
        for &b in &self.grain_id {
            h ^= u64::from(b);
            h = h.wrapping_mul(FNV_PRIME);
        }
        h
    }

    /// Map this key deterministically onto `[0, shard_count)`. A `shard_count` of
    /// `0` or `1` maps every key to `0`; larger counts take the hash's low bits on
    /// the platform's `usize` width.
    #[must_use]
    pub fn shard_index(&self, shard_count: usize) -> usize {
        if shard_count <= 1 {
            0
        } else {
            (self.stable_hash() as usize) % shard_count
        }
    }
}

/// Monotonic incarnation epoch fencing a grain activation.
///
/// Minted atomically by `GrainStorageAdapter::fence_bump_and_load`, at or above a counter the
/// arbiter seeds from the membership view. A stateless worker without durability takes the
/// counter's value itself.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct GrainEpoch(pub u64);

impl GrainEpoch {
    /// Epoch `0`, strictly below every minted incarnation epoch (`>= 1`).
    pub const ZERO: Self = Self(0);

    /// Pack `(ring_view_epoch, arbiter_seq)` into a 64-bit volatile epoch. Epoch
    /// order is the lexicographic pair order, so `(2, 0)` follows `(1, 77)` even
    /// though the sequence half resets; the packed value is monotonic only while
    /// callers advance the pair in that order.
    #[must_use]
    pub const fn volatile(ring_view_epoch: u32, arbiter_seq: u32) -> Self {
        Self(((ring_view_epoch as u64) << 32) | (arbiter_seq as u64))
    }

    /// Extract the upper 32 bits. The arbiter reports its membership view separately.
    #[must_use]
    pub const fn ring_view_epoch(self) -> u32 {
        (self.0 >> 32) as u32
    }

    /// Extract the lower 32 bits of the epoch.
    #[must_use]
    pub const fn arbiter_seq(self) -> u32 {
        self.0 as u32
    }

    /// Raw 64-bit numeric epoch.
    #[must_use]
    pub const fn as_u64(self) -> u64 {
        self.0
    }
}

impl From<u64> for GrainEpoch {
    fn from(value: u64) -> Self {
        Self(value)
    }
}

/// 128-bit causal call-tree token enabling deadlock-free `CallChain` reentrancy.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ChainId(pub u128);

impl ChainId {
    #[must_use]
    pub const fn as_u128(self) -> u128 {
        self.0
    }
}

impl From<u128> for ChainId {
    fn from(value: u128) -> Self {
        Self(value)
    }
}

/// 128-bit idempotency token for in-flight coalescing and dedup of retried
/// calls. At-most-once delivery holds while a token stays inside the grain's
/// retained dedup ring (`GrainOptions::dedup_capacity`,
/// [`DEFAULT_DEDUP_CAPACITY`] entries by default); a token evicted from that
/// finite ring can be re-executed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct RequestId(pub u128);

impl RequestId {
    #[must_use]
    pub const fn as_u128(self) -> u128 {
        self.0
    }
}

impl From<u128> for RequestId {
    fn from(value: u128) -> Self {
        Self(value)
    }
}

/// Unique 128-bit durable reminder identifier.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ReminderId(pub u128);

impl ReminderId {
    #[must_use]
    pub const fn as_u128(self) -> u128 {
        self.0
    }
}

impl From<u128> for ReminderId {
    fn from(value: u128) -> Self {
        Self(value)
    }
}

/// Unique 128-bit minority-partition branch identifier for `PartitionPolicy::Availability`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct BranchId(pub u128);

impl BranchId {
    #[must_use]
    pub const fn as_u128(self) -> u128 {
        self.0
    }

    /// The branch ID that node `node_name`, in incarnation `creation`, allocates with its
    /// branch counter `seq`: a stable 128-bit hash of the whole tuple, so IDs from
    /// different nodes or incarnations collide only by chance.
    #[must_use]
    pub fn mint(node_name: &str, creation: u32, seq: u64) -> Self {
        // FNV-1a over 128 bits, dependency-free and stable across builds. `0xff` never
        // occurs in UTF-8, so it ends the name and the fixed-width fields cannot shift.
        const OFFSET: u128 = 0x6c62_272e_07bb_0142_62b8_2175_6295_c58d;
        const PRIME: u128 = 0x0000_0000_0100_0000_0000_0000_0000_013b;
        let bytes = node_name
            .bytes()
            .chain([0xff])
            .chain(creation.to_be_bytes())
            .chain(seq.to_be_bytes());
        Self(bytes.fold(OFFSET, |hash, byte| {
            (hash ^ u128::from(byte)).wrapping_mul(PRIME)
        }))
    }
}

impl From<u128> for BranchId {
    fn from(value: u128) -> Self {
        Self(value)
    }
}

/// Activation topology for a registered grain type.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ActivationMode {
    /// Cluster-wide single activation per [`GrainKey`]. Arbiter admission on a node
    /// compares the node's total in-flight wakes against
    /// `max_concurrent_activations`.
    Single {
        /// Node-wide in-flight threshold for admitting a wake for this grain type.
        max_concurrent_activations: u32,
    },
    /// Node-local stateless worker pool bypassing the arbiter ring, epochs, and directory.
    StatelessWorker {
        /// Maximum local workers spawned per node.
        max_local_workers: u32,
    },
}

impl Default for ActivationMode {
    fn default() -> Self {
        Self::Single {
            max_concurrent_activations: DEFAULT_MAX_CONCURRENT_ACTIVATIONS,
        }
    }
}

/// Durability guarantees for a grain type.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DurabilityMode {
    /// Volatile in-memory state only; crash restarts fresh.
    #[default]
    None,
    /// Explicit fenced state snapshots on `persist` and clean passivation.
    Snapshot,
    /// Message- and effect-sourced durable journal backed by fenced snapshots.
    Journal,
}

/// Controls which inbound envelopes are appended to the WAL in `DurabilityMode::Journal`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum JournalFilter {
    /// Journal every call, cast, and reminder turn.
    #[default]
    All,
    /// Journal calls and reminders while allowing volatile casts without disk writes.
    CallsAndRemindersOnly,
}

/// CAP partition behavior for single-activation grains.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PartitionPolicy {
    /// Majority quorum required for activation/reads, bounded by `lease_ttl`.
    Consistency {
        /// Maximum lease window without majority contact before halting local grains.
        /// A window shorter than [`MIN_LEASE_TTL`] counts as that one.
        lease_ttl: Duration,
    },
    /// Minority partitions activate under isolated branch records and reconcile via `merge`.
    Availability,
}

impl Default for PartitionPolicy {
    fn default() -> Self {
        Self::Consistency {
            lease_ttl: DEFAULT_LEASE_TTL,
        }
    }
}

/// Concurrency and reentrancy mode for inbound messages while a turn is suspended.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ReentrancyPolicy {
    /// Strictly one active turn at a time; all other envelopes wait FIFO.
    #[default]
    None,
    /// Allow only calls carrying the active `ChainId` while awaiting outbound calls.
    CallChain,
    /// Allow arbitrary envelopes to interleave at async suspension points.
    Interleave,
}

/// Configuration for a registered grain type.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GrainOptions {
    pub activation: ActivationMode,
    pub durability: DurabilityMode,
    pub journal_filter: JournalFilter,
    pub partition: PartitionPolicy,
    pub reentrancy: ReentrancyPolicy,
    pub idle_timeout: Option<Duration>,
    pub drain_window: Duration,
    pub schema: u32,
    pub dedup_capacity: usize,
    /// Maximum journal records retained before `DurabilityMode::Journal` automatically compacts
    /// a fenced snapshot and prunes the journal (zero disables auto-compaction).
    pub max_journal_entries_before_snapshot: usize,
    /// Most requests (calls, casts, and reminders) one activation holds, waiting or running.
    /// Further ones fail with [`GrainError::ActivationQueueFull`]. Zero is treated as one.
    pub max_queued_requests: usize,
}

impl Default for GrainOptions {
    fn default() -> Self {
        Self::single()
    }
}

impl GrainOptions {
    /// Default single-activation grain options.
    #[must_use]
    pub const fn single() -> Self {
        Self {
            activation: ActivationMode::Single {
                max_concurrent_activations: DEFAULT_MAX_CONCURRENT_ACTIVATIONS,
            },
            durability: DurabilityMode::None,
            journal_filter: JournalFilter::All,
            partition: PartitionPolicy::Consistency {
                lease_ttl: DEFAULT_LEASE_TTL,
            },
            reentrancy: ReentrancyPolicy::None,
            idle_timeout: None,
            drain_window: DEFAULT_DRAIN_WINDOW,
            schema: 1,
            dedup_capacity: DEFAULT_DEDUP_CAPACITY,
            max_journal_entries_before_snapshot: DEFAULT_MAX_JOURNAL_ENTRIES_BEFORE_SNAPSHOT,
            max_queued_requests: DEFAULT_MAX_QUEUED_REQUESTS,
        }
    }

    /// Stateless local worker pool options bypassing the arbiter ring and directory.
    #[must_use]
    pub const fn stateless_worker(max_local_workers: u32) -> Self {
        Self {
            activation: ActivationMode::StatelessWorker { max_local_workers },
            durability: DurabilityMode::None,
            journal_filter: JournalFilter::All,
            partition: PartitionPolicy::Consistency {
                lease_ttl: DEFAULT_LEASE_TTL,
            },
            reentrancy: ReentrancyPolicy::None,
            idle_timeout: None,
            drain_window: DEFAULT_DRAIN_WINDOW,
            schema: 1,
            dedup_capacity: DEFAULT_DEDUP_CAPACITY,
            max_journal_entries_before_snapshot: DEFAULT_MAX_JOURNAL_ENTRIES_BEFORE_SNAPSHOT,
            max_queued_requests: DEFAULT_MAX_QUEUED_REQUESTS,
        }
    }

    #[must_use]
    pub const fn durability(mut self, durability: DurabilityMode) -> Self {
        self.durability = durability;
        self
    }

    #[must_use]
    pub const fn journal_filter(mut self, filter: JournalFilter) -> Self {
        self.journal_filter = filter;
        self
    }

    #[must_use]
    pub const fn partition(mut self, partition: PartitionPolicy) -> Self {
        self.partition = partition;
        self
    }

    #[must_use]
    pub const fn reentrancy(mut self, reentrancy: ReentrancyPolicy) -> Self {
        self.reentrancy = reentrancy;
        self
    }

    #[must_use]
    pub const fn idle_timeout(mut self, idle_timeout: Option<Duration>) -> Self {
        self.idle_timeout = idle_timeout;
        self
    }

    #[must_use]
    pub const fn drain_window(mut self, drain_window: Duration) -> Self {
        self.drain_window = drain_window;
        self
    }

    #[must_use]
    pub const fn schema(mut self, schema: u32) -> Self {
        self.schema = schema;
        self
    }

    #[must_use]
    pub const fn dedup_capacity(mut self, capacity: usize) -> Self {
        self.dedup_capacity = capacity;
        self
    }

    /// Set the journal record threshold that triggers automatic snapshot compaction in
    /// `DurabilityMode::Journal` (`0` disables automatic compaction).
    #[must_use]
    pub const fn max_journal_entries_before_snapshot(mut self, threshold: usize) -> Self {
        self.max_journal_entries_before_snapshot = threshold;
        self
    }

    /// Set how many requests (calls, casts, and reminders) one activation holds, waiting or
    /// running, before it refuses more with [`GrainError::ActivationQueueFull`]. A value of
    /// zero is treated as one.
    #[must_use]
    pub const fn max_queued_requests(mut self, max_queued: usize) -> Self {
        self.max_queued_requests = max_queued;
        self
    }

    /// Set how many grains of this type may wake at once on a node, from the start of a wake
    /// until the grain is ready. The node-wide limit applies as well.
    /// A value of zero is treated as one. Applies to single activation only.
    #[must_use]
    pub const fn max_concurrent_activations(mut self, max_concurrent: u32) -> Self {
        if let ActivationMode::Single {
            max_concurrent_activations,
        } = &mut self.activation
        {
            *max_concurrent_activations = max_concurrent;
        }
        self
    }
}

/// Error returned when a storage operation presents a superseded incarnation epoch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StaleEpoch {
    pub attempted_epoch: u64,
    pub current_epoch: u64,
}

impl fmt::Display for StaleEpoch {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "stale grain epoch: attempted {}, current {}",
            self.attempted_epoch, self.current_epoch
        )
    }
}

impl core::error::Error for StaleEpoch {}

/// Typed error surface for the grain storage contract.
///
/// `StaleEpoch` chains its typed cause through [`core::error::Error::source`];
/// the other variants are their own root cause.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StorageError {
    StaleEpoch(StaleEpoch),
    NonMonotonicJournal {
        last_seq: u64,
        last_step: u32,
        attempted_seq: u64,
        attempted_step: u32,
    },
    CorruptData(String),
    Io(String),
    NotFound,
    InjectedFault(String),
    /// A branch merge found a branch rewritten or already merged since it was read; the
    /// merge wrote nothing.
    BranchChanged,
    /// The branch was already merged into the main copy, so it cannot be written again.
    BranchSealed,
    /// A write of `len` bytes exceeds the store's `max`-byte record limit; nothing was
    /// written.
    RecordTooLarge {
        len: u64,
        max: u64,
    },
}

impl fmt::Display for StorageError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::StaleEpoch(s) => s.fmt(f),
            Self::NonMonotonicJournal {
                last_seq,
                last_step,
                attempted_seq,
                attempted_step,
            } => write!(
                f,
                "non-monotonic journal append: last=({last_seq}, {last_step}), attempted=({attempted_seq}, {attempted_step})"
            ),
            Self::CorruptData(msg) => write!(f, "corrupt grain storage data: {msg}"),
            Self::Io(msg) => write!(f, "grain storage I/O error: {msg}"),
            Self::NotFound => f.write_str("grain record not found"),
            Self::InjectedFault(msg) => write!(f, "injected storage fault: {msg}"),
            Self::BranchChanged => f.write_str("a branch changed while it was being merged"),
            Self::BranchSealed => f.write_str("the branch was already merged into the main copy"),
            Self::RecordTooLarge { len, max } => write!(
                f,
                "grain storage write of {len} bytes exceeds the {max}-byte record limit"
            ),
        }
    }
}

impl core::error::Error for StorageError {
    fn source(&self) -> Option<&(dyn core::error::Error + 'static)> {
        match self {
            Self::StaleEpoch(s) => Some(s),
            _ => None,
        }
    }
}

impl From<StaleEpoch> for StorageError {
    fn from(value: StaleEpoch) -> Self {
        Self::StaleEpoch(value)
    }
}

/// Why branch reconciliation refused to run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReconcileRefusal {
    /// It was called from a turn of the grain it would reconcile, which would wait on itself.
    OwnTurn,
    /// A synchronous reconciliation on a host with cluster routing found no main copy
    /// running on this node. It cannot route the merge to another node, and activating the
    /// main copy here could fence the one running elsewhere and drop its unsaved state.
    MainCopyNotLocal,
}

/// Unified typed error surface for core grain operations.
///
/// `StaleEpoch` and `Storage` chain their nested cause through
/// [`core::error::Error::source`] (`StaleEpoch` itself, then the inner
/// [`StorageError`]); the other variants are their own root cause.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GrainError {
    StaleEpoch(StaleEpoch),
    Storage(StorageError),
    MinorityPartition,
    LeaseExpired,
    ReentrantStateConflict {
        start_rev: u64,
        current_rev: u64,
    },
    NewerSchema {
        stored: u32,
        code: u32,
    },
    MissingUpcast {
        from_schema: u32,
        target_schema: u32,
    },
    MissingJournalUpcast {
        from_schema: u32,
        target_schema: u32,
    },
    MissingMergeHandler,
    CorruptSnapshot(String),
    ActivationQueueFull,
    GrainNotFound,
    /// No implementation for the requested grain type is registered.
    UnregisteredGrainType {
        grain_type: Atom,
    },
    /// A registration already uses this type name with another callback kind.
    RegistrationKindMismatch {
        grain_type: Atom,
        registered: String,
        requested: String,
    },
    /// The registered state codec could not restore a persisted snapshot.
    StateDecode {
        schema_version: u32,
        detail: String,
    },
    ReminderNotFound(ReminderId),
    HandoffFailed(String),
    /// The caller's deadline passed before the call's reply arrived.
    CallTimedOut,
    /// A passivation attempt found work that kept the activation resident.
    PassivationRefused,
    InvalidKey(String),
    ReconcileRefused(ReconcileRefusal),
    /// Replaying journal turn `turn_seq` asked for different effects than the turn recorded.
    ReplayDiverged {
        turn_seq: u64,
    },
    /// `persist`, `schedule_reminder` or `cancel_reminder` was called inside an effect of a
    /// [`DurabilityMode::Journal`] grain. Replay returns the effect's result without running
    /// it, and a retry runs all of it again, so neither could tell what the call had done.
    NestedInEffect,
    /// Cluster node `node` hosts the durable grain type `grain_type` with a different store
    /// than this node, so an activation here could read state older than that node wrote.
    StoreMismatch {
        grain_type: Atom,
        node: NodeName,
    },
}

impl fmt::Display for GrainError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::StaleEpoch(s) => s.fmt(f),
            Self::Storage(e) => e.fmt(f),
            Self::MinorityPartition => f.write_str("minority partition"),
            Self::LeaseExpired => f.write_str("consistency quorum lease expired"),
            Self::ReentrantStateConflict {
                start_rev,
                current_rev,
            } => write!(
                f,
                "reentrant state conflict: start_rev={start_rev}, current_rev={current_rev}"
            ),
            Self::NewerSchema { stored, code } => write!(
                f,
                "stored grain schema {stored} is newer than running code schema {code}"
            ),
            Self::MissingUpcast {
                from_schema,
                target_schema,
            } => write!(
                f,
                "missing snapshot upcast step from schema {from_schema} toward {target_schema}"
            ),
            Self::MissingJournalUpcast {
                from_schema,
                target_schema,
            } => write!(
                f,
                "missing journal upcast_entry step from schema {from_schema} toward {target_schema}"
            ),
            Self::MissingMergeHandler => {
                f.write_str("availability partition policy requires a merge handler")
            }
            Self::CorruptSnapshot(msg) => write!(f, "corrupt grain snapshot: {msg}"),
            Self::ActivationQueueFull => {
                f.write_str("grain activation or request queue limit reached")
            }
            Self::GrainNotFound => f.write_str("grain not found"),
            Self::UnregisteredGrainType { grain_type } => {
                write!(f, "grain type `{grain_type}` is not registered")
            }
            Self::RegistrationKindMismatch {
                grain_type,
                registered,
                requested,
            } => write!(
                f,
                "grain type `{grain_type}` is registered as {registered}, cannot register as {requested}"
            ),
            Self::StateDecode {
                schema_version,
                detail,
            } => write!(
                f,
                "cannot restore grain state for schema_version {schema_version}: {detail};                  increment the schema version and implement upcast when changing the persisted state shape"
            ),
            Self::ReminderNotFound(id) => write!(f, "reminder {:?} not found", id),
            Self::HandoffFailed(msg) => write!(f, "grain handoff failed: {msg}"),
            Self::CallTimedOut => f.write_str("grain call timed out"),
            Self::PassivationRefused => f.write_str("grain remained active during passivation"),
            Self::InvalidKey(msg) => write!(f, "invalid grain key: {msg}"),
            Self::ReplayDiverged { turn_seq } => write!(
                f,
                "replayed journal turn {turn_seq} asked for different effects than it recorded"
            ),
            Self::NestedInEffect => f.write_str(
                "persist, schedule_reminder and cancel_reminder cannot run inside an effect of a \
                 journaled grain; call them before or after it",
            ),
            Self::StoreMismatch { grain_type, node } => write!(
                f,
                "node {node} hosts durable grain type {grain_type} with a different store; \
                 every node that hosts it must register it with one shared store",
                node = node.as_str(),
                grain_type = grain_type.as_str()
            ),
            Self::ReconcileRefused(ReconcileRefusal::OwnTurn) => {
                f.write_str("cannot reconcile a grain's branches from inside one of its own turns")
            }
            Self::ReconcileRefused(ReconcileRefusal::MainCopyNotLocal) => f.write_str(
                "the grain's main copy is not running on this node and a synchronous \
                 reconciliation cannot reach another node; use reconcile_branches, which \
                 routes the merge to the main copy",
            ),
        }
    }
}

impl core::error::Error for GrainError {
    fn source(&self) -> Option<&(dyn core::error::Error + 'static)> {
        match self {
            Self::StaleEpoch(s) => Some(s),
            Self::Storage(e) => Some(e),
            _ => None,
        }
    }
}

impl From<StaleEpoch> for GrainError {
    fn from(value: StaleEpoch) -> Self {
        Self::StaleEpoch(value)
    }
}

impl From<StorageError> for GrainError {
    fn from(value: StorageError) -> Self {
        match value {
            StorageError::StaleEpoch(s) => Self::StaleEpoch(s),
            other => Self::Storage(other),
        }
    }
}
