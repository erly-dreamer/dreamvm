//! Representation-neutral ETS table identity and option values.

// ---------------------------------------------------------------------------
// TableType
// ---------------------------------------------------------------------------

/// The logical type of an ETS table.
///
/// Controls uniqueness and deduplication semantics for objects stored in the
/// table. The backend is selected by type: `set` and `bag`/`duplicate_bag`
/// use an `IndexMap`; `ordered_set` uses a private topology-preserving AVL.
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

impl AccessMode {
    /// Encode as a `u8` for storage in an `AtomicU8` (the live, lock-free-
    /// readable copy on `Table`). The mapping is stable and arbitrary.
    #[inline]
    pub(crate) fn to_u8(self) -> u8 {
        match self {
            AccessMode::Public => 0,
            AccessMode::Protected => 1,
            AccessMode::Private => 2,
        }
    }

    /// Decode an `AccessMode` encoded by [`AccessMode::to_u8`]. Any unknown
    /// value falls back to `Private` (the most restrictive mode), so a corrupt
    /// atomic never widens access.
    #[inline]
    pub(crate) fn from_u8(n: u8) -> Self {
        match n {
            0 => AccessMode::Public,
            1 => AccessMode::Protected,
            _ => AccessMode::Private,
        }
    }
}

// ---------------------------------------------------------------------------
// WriteConcurrency
// ---------------------------------------------------------------------------

/// OTP `erl_db_hash.c::NLOCKS_WITH_ITEM_COUNTERS` (line 98): the minimum, and
/// the floor, for an explicit-granularity hash table's lock count.
pub(crate) const NLOCKS_WITH_ITEM_COUNTERS: u32 = 64;

/// The `write_concurrency` table option in the tri-state (plus lock count)
/// shape needed to reproduce `ets:info(T, write_concurrency)`.
///
/// OTP records the requested form into per-table status flags at creation and
/// derives the introspection term from the resulting flags. DREAM does not
/// implement per-lock sharding, but it retains enough to reproduce OTP's
/// return exactly; see [`effective_write_concurrency`] for the
/// `(type, access, option)` derivation.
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

impl WriteConcurrency {
    /// Reduce a requested `debug_hash_fixed_number_of_locks` count to the
    /// `nlocks` a hash table actually allocates: round the request down to the
    /// nearest power of two, then clamp up to the 64-lock floor.
    ///
    /// OTP source: `erts/emulator/beam/erl_db_hash.c` table init, lines
    /// 1044-1049 -- `tb->nlocks = 1 << (erts_fit_in_bits_uint(tb->nlocks) - 1)`
    /// (highest power of two `<=` request) then the `NLOCKS_WITH_ITEM_COUNTERS`
    /// = 64 floor. The caller has already rejected out-of-range requests
    /// (`N < 1` / `N > 32768`) per `erl_db.c::ets_new_2` lines 2645-2646, so
    /// `requested >= 1` here.
    pub(crate) fn explicit_nlocks(requested: u32) -> u32 {
        debug_assert!(
            requested >= 1,
            "lock-count bounds are enforced before reduction"
        );
        // Highest power of two <= requested (i.e. `1 << floor(log2(requested))`).
        let pow2_down = 1u32 << (u32::BITS - 1 - requested.leading_zeros());
        pow2_down.max(NLOCKS_WITH_ITEM_COUNTERS)
    }
}

/// Compute the `ets:info(T, write_concurrency)` value from the table's type,
/// access mode, and requested option, a pure function mirroring OTP's
/// status-flag derivation.
///
/// A `private` table always reports `false` regardless of the requested option.
/// Otherwise the requested form is reflected verbatim. The `ExplicitLocks`
/// tuple is hash-only: an `ordered_set` request raises `badarg` at creation, so
/// that combination never reaches here.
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
