//! Representation-neutral ETS table identity and option values.

// ---------------------------------------------------------------------------
// TableType
// ---------------------------------------------------------------------------

/// The logical type of an ETS table.
///
/// Controls uniqueness and deduplication semantics for objects stored in the
/// table. Hash tables (`set`, `bag`, and `duplicate_bag`) use lock-striped
/// open-addressed shards in `dreamvm-core-heap::ets_full`; `ordered_set` uses
/// an order-statistic B-tree (or contention-adapting `DbTableCATree` when
/// concurrent writes are enabled).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TableType {
    /// Unique key; one entry per key. Unordered.
    Set,
    /// Multiple entries per key; identical objects (via `==`) deduplicated.
    Bag,
    /// Multiple entries per key; no deduplication.
    DuplicateBag,
    /// Unique key; one entry per key. Ordered by BEAM term ordering.
    OrderedSet,
}

impl TableType {
    /// Returns `true` if this table type allows multiple objects per key.
    pub fn is_bag(self) -> bool {
        matches!(self, Self::Bag | Self::DuplicateBag)
    }

    /// Returns `true` if this table type deduplicates identical objects.
    pub fn deduplicates(self) -> bool {
        matches!(self, Self::Bag)
    }

    /// Returns `true` if iteration order is guaranteed to be key-ordered.
    pub fn is_ordered(self) -> bool {
        matches!(self, Self::OrderedSet)
    }
}

// ---------------------------------------------------------------------------
// AccessMode
// ---------------------------------------------------------------------------

/// ETS table access mode.
///
/// Controls which processes may read from or write to the table.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AccessMode {
    /// Any process may read and write.
    Public,
    /// Owner may read and write; all other processes may read. This is the
    /// default.
    Protected,
    /// Only the owner may read or write.
    Private,
}

// ---------------------------------------------------------------------------
// WriteConcurrency
// ---------------------------------------------------------------------------

/// Largest lock count the hash backend allocates; larger requests clamp to it.
pub(crate) const MAX_EXPLICIT_LOCKS: u32 = 32_768;

/// Reduces a requested explicit lock count to the hash backend's actual lock
/// count: rounded down to a power of two, floored at `64` and capped at
/// [`MAX_EXPLICIT_LOCKS`].
pub(crate) const fn reduce_explicit_locks(requested: u32) -> u32 {
    if requested <= 64 {
        return 64;
    }
    let capped = if requested > MAX_EXPLICIT_LOCKS {
        MAX_EXPLICIT_LOCKS
    } else {
        requested
    };
    1_u32 << (31 - capped.leading_zeros())
}

/// The `write_concurrency` table option in the tri-state (plus lock count)
/// shape needed to reproduce `ets:info(T, write_concurrency)`.
///
/// OTP records the requested form into per-table status flags at creation and
/// derives the introspection term from the resulting flags. DREAM selects
/// lock-striped hash shards or `DbTableCATree` storage from this policy and
/// retains the creation-time setting to reproduce `ets:info/2` across
/// subsequent `ets:setopts/2` calls; see [`effective_write_concurrency`] for
/// the `(type, access, option)` derivation.
///
/// The [`ExplicitLocks`](Self::ExplicitLocks) count is stored already reduced
/// to the hash backend's actual lock count, not the raw request: the requested
/// value is rounded down to the nearest power of two, then clamped up to a
/// floor of 64. So `N` in `{1, 2, 100}` all report `64`, and `ets:info/2`
/// echoes what the running table would report.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum WriteConcurrency {
    /// `{write_concurrency, false}`, also the `ets:new/2` default. No
    /// fine-grained locking; `ets:info/2` reports `false`.
    #[default]
    Off,
    /// `{write_concurrency, true}`. Fine-grained locking; `ets:info/2` reports
    /// `true`.
    On,
    /// `{write_concurrency, auto}`. Automatic lock granularity; `ets:info/2`
    /// reports `auto`.
    Auto,
    /// `{write_concurrency, {debug_hash_fixed_number_of_locks, N}}`. Hash tables
    /// only (an `ordered_set` request raises `badarg` at creation). The stored
    /// count is the reduced lock count (see the type doc), so `ets:info/2`
    /// reports `{debug_hash_fixed_number_of_locks, nlocks}`.
    ExplicitLocks(u32),
}

/// Compute the creation-time `ets:info(T, write_concurrency)` value from the
/// table's type, creation-time access mode, and requested option, mirroring OTP's
/// status-flag derivation. Concurrency flags are frozen at creation and retained
/// across subsequent protection changes via `ets:setopts/2`.
///
/// A `private` table always reports `false` regardless of the requested option.
/// Otherwise the requested form is reflected, with an `ExplicitLocks` count
/// reduced to the backend's actual lock count so the reported and allocated
/// counts agree for every typed request. The `ExplicitLocks` tuple is
/// hash-only: an `ordered_set` request raises `badarg` at creation, so that
/// combination never reaches here.
pub fn effective_write_concurrency(
    table_type: TableType,
    access: AccessMode,
    requested: WriteConcurrency,
) -> WriteConcurrency {
    if access == AccessMode::Private {
        return WriteConcurrency::Off;
    }
    match (table_type, requested) {
        // Unreachable: `ordered_set` + explicit lock count is rejected at
        // creation, so it is never stored. Mapped to plain fine-locking purely
        // for totality.
        (TableType::OrderedSet, WriteConcurrency::ExplicitLocks(_)) => WriteConcurrency::On,
        (_, WriteConcurrency::ExplicitLocks(n)) => {
            WriteConcurrency::ExplicitLocks(reduce_explicit_locks(n))
        }
        (_, other) => other,
    }
}

/// An opaque ETS table identifier.
///
/// Assigned by the ETS registry as a monotonically increasing
/// integer and used only by Rust-side registry callers. BEAM code receives an
/// Erlang reference for an anonymous table, matching OTP's `make_tid` result.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct TableId(pub u64);
