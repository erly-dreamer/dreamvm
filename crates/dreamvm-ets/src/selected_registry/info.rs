//! Table info and directory snapshots: info items, values, statistics, and host snapshots.

use dreamvm_term::Pid;
use erly_symbols::Atom;

use crate::{TableId, TableType, WriteConcurrency};

// @generated-imports
use super::handles::{ResidentEtsPublicHandle, ResidentEtsTid};

/// Immutable, generation-qualified view of every live selected table handle.
#[must_use = "an ETS directory snapshot must be consumed or retired"]
pub struct ResidentEtsDirectorySnapshot {
    pub(crate) generation: u64,
    pub(crate) entries: Box<[(TableId, ResidentEtsPublicHandle)]>,
}

impl ResidentEtsDirectorySnapshot {
    /// Directory generation frozen with this handle cohort.
    #[must_use]
    pub const fn generation(&self) -> u64 {
        self.generation
    }

    /// Number of handles in the frozen directory.
    #[must_use]
    pub const fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether the frozen directory is empty.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Internal nonreused identity at one admitted live-directory ordinal.
    #[must_use]
    pub fn table_id(&self, ordinal: usize) -> Option<TableId> {
        self.entries.get(ordinal).map(|(id, _)| *id)
    }

    /// Borrow one handle in deterministic table-creation order.
    #[must_use]
    pub fn handle(&self, ordinal: usize) -> Option<&ResidentEtsPublicHandle> {
        self.entries.get(ordinal).map(|(_, handle)| handle)
    }
}

/// Why a selected directory snapshot could not be frozen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResidentEtsDirectorySnapshotFailure {
    /// Exact handle storage could not be reserved before observation.
    Allocation,
}

/// Plain host-facing observation of one live table.
pub struct ResidentEtsHostTableInfo {
    /// Current owner at the time this row was copied.
    pub owner: Pid,
    /// Creation or current table name.
    pub name: Atom,
    /// Logical table kind.
    pub table_type: TableType,
    /// Number of objects in the observed immutable version.
    pub object_count: usize,
}

/// Why a panic-safe host table snapshot was omitted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResidentEtsTryHostSnapshotFailure {
    /// A directory, metadata, or table publication lock was unavailable.
    Busy,
    /// Exact host-only result storage could not be reserved.
    Allocation,
    /// The crashdump's caller-supplied deadline elapsed.
    Deadline,
}

/// One item accepted by OTP 29.0.5 `ets:info/2`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResidentEtsInfoItem {
    /// Refcounted binary roots retained by table objects.
    Binary,
    /// Compressed-storage creation flag.
    Compressed,
    /// Decentralized-counter creation flag.
    DecentralizedCounters,
    /// Whether any process currently fixes the table.
    Fixed,
    /// Current heir pid or `none`.
    Heir,
    /// Anonymous magic-reference table identity.
    Id,
    /// One-based tuple key position.
    Keypos,
    /// Implementation-owned table footprint in words.
    Memory,
    /// Creation or current table name.
    Name,
    /// Whether the name is a public table locator.
    NamedTable,
    /// VM node hosting the table.
    Node,
    /// Current table owner.
    Owner,
    /// Read/write access policy.
    Protection,
    /// Read-concurrency creation flag.
    ReadConcurrency,
    /// Legacy wall-clock fixation detail.
    SafeFixed,
    /// Monotonic fixation detail.
    SafeFixedMonotonicTime,
    /// Number of retained objects.
    Size,
    /// Backend-owned internal statistics.
    Stats,
    /// Logical table kind.
    Type,
    /// Effective write-concurrency setting.
    WriteConcurrency,
}

impl ResidentEtsInfoItem {
    /// Parse exactly the item atoms accepted by the pinned OTP runtime.
    #[must_use]
    pub fn from_name(name: &str) -> Option<Self> {
        Some(match name {
            "binary" => Self::Binary,
            "compressed" => Self::Compressed,
            "decentralized_counters" => Self::DecentralizedCounters,
            "fixed" => Self::Fixed,
            "heir" => Self::Heir,
            "id" => Self::Id,
            "keypos" => Self::Keypos,
            "memory" => Self::Memory,
            "name" => Self::Name,
            "named_table" => Self::NamedTable,
            "node" => Self::Node,
            "owner" => Self::Owner,
            "protection" => Self::Protection,
            "read_concurrency" => Self::ReadConcurrency,
            "safe_fixed" => Self::SafeFixed,
            "safe_fixed_monotonic_time" => Self::SafeFixedMonotonicTime,
            "size" => Self::Size,
            "stats" => Self::Stats,
            "type" => Self::Type,
            "write_concurrency" => Self::WriteConcurrency,
            _ => return None,
        })
    }
}

/// Scalar or identity value frozen by one selected `ets:info/2` read.
#[must_use = "an ETS info value must be built or retired"]
pub enum ResidentEtsInfoValue {
    /// Ordered metadata fields returned by the complete info query.
    Fields(Vec<(Atom, ResidentEtsInfoValue)>),
    /// Canonical atom result.
    Atom(Atom),
    /// Canonical boolean result.
    Boolean(bool),
    /// Non-negative integer result.
    Unsigned(u64),
    /// Canonical process identity.
    Pid(Pid),
    /// Anonymous payload-bearing table identity.
    Tid(ResidentEtsTid),
    /// Effective write-concurrency setting.
    WriteConcurrency(WriteConcurrency),
    /// OTP-shaped internal hash statistics fields.
    Statistics(ResidentEtsInfoStatistics),
}

/// Internal backend geometry returned by selected `ets:info(T, stats)`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ResidentEtsInfoStatistics {
    /// Number of live key buckets.
    pub active_slots: usize,
    /// Mean retained-object count per key bucket.
    pub average: f64,
    /// Population deviation of objects per key bucket.
    pub real_deviation: f64,
    /// OTP-compatible expected deviation field.
    pub expected_deviation: f64,
    /// Minimum object count in a live bucket.
    pub minimum: usize,
    /// Maximum object count in a live bucket.
    pub maximum: usize,
    /// Retained fixation tombstones. The selected owner has no producer yet.
    pub kept_items: usize,
    /// Number of storage publication locks represented by this owner.
    pub locks: usize,
}

/// Immutable metadata and scalar observation of one exact live table.
#[must_use = "an ETS info snapshot must be built or retired"]
pub struct ResidentEtsInfoSnapshot {
    /// Exact requested item.
    pub item: ResidentEtsInfoItem,
    /// Frozen value for a non-traversal item.
    pub value: Option<ResidentEtsInfoValue>,
}
