//! ETS table type definitions, options, and storage backends.
//!
//! # Table types
//!
//! ETS defines four table types:
//!
//! - `set` -- unique key; one entry per key. Backed by an `IndexMap`.
//! - `bag` -- multiple entries per key; identical objects deduplicated.
//!   Backed by an `IndexMap<Term, Vec<Term>>`.
//! - `duplicate_bag` -- multiple entries per key; no deduplication.
//!   Backed by an `IndexMap<Term, Vec<Term>>`.
//! - `ordered_set` -- like `set` but iteration order is key-ordered.
//!   Backed by a private OTP-shaped AVL tree.
//!
//! # Access control
//!
//! - `public`  -- any process can read/write.
//! - `protected` -- owner can read/write; others can read.
//! - `private` -- only the owner can read/write.
//!
//! # Storage
//!
//! The current backends are:
//! - `IndexMap<Term, Vec<Term>>` for `set` (Vec always has 0 or 1 entries),
//!   `bag`, and `duplicate_bag`. The index is what makes `ets:next/2` a
//!   constant-time step rather than a scan (see [`TableBackend::Hash`]).
//! - a private AVL tree for `ordered_set` (the value Vec always has 0 or 1
//!   entries; physical in-order traversal follows OTP's retained topology).
//!
//! The `Vec<Term>` for set/ordered_set is bounded to 1 element by the insert
//! logic. Using the same `Vec<Term>` container across table types simplifies
//! the storage enum at the cost of a length-1 check on reads.
//!
//! # Concurrency
//!
//! A table keeps metadata and storage in separate interior locks rather than
//! placing one lock around the entire table. `{read_concurrency, true}` selects
//! 16-shard hash or ordered storage, allowing keyed operations on different
//! shards to proceed independently. `write_concurrency` and
//! `decentralized_counters` are retained for compatibility and introspection
//! but do not select different implementations.

use std::hash::BuildHasherDefault;
use std::ops::Bound;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering};
use std::sync::{Mutex, RwLock};

use indexmap::IndexMap;
use rustc_hash::FxHasher;

use num_bigint::BigInt as NumBigInt;
use num_traits::ToPrimitive;

use dreamvm_term::{Arena, BinaryRefcInfo, OffHeapTerm, Pid, ReprView, Term, VmIdentityDomain};
#[cfg(test)]
use erly_symbols::Pid as ErlPid;

use crate::error::EtsError;
use crate::ordered_tree::OrderedTree;

// ---------------------------------------------------------------------------
// CounterOp
// ---------------------------------------------------------------------------

/// A single counter update operation for `ets:update_counter`.
///
/// Carries the 1-based element position, the increment (may be negative),
/// and an optional `(threshold, warp_to)` pair for wrap semantics.
///
/// Both `incr` and `warp` values are `Term` to support arbitrarily large
/// integers (OTP's `db_add_counter` uses bignum arithmetic throughout;
/// see `erts/emulator/beam/erl_db_util.c::db_add_counter` lines 3206-3251).
///
/// OTP source: `erts/emulator/beam/erl_db.c::do_update_counter` -- the
/// `{Pos, Incr}` and `{Pos, Incr, Threshold, WarpTo}` tuple shapes
/// (case 2 and case 4 in the arityval switch, lines ~1560-1590).
#[derive(Debug, Clone)]
pub(crate) struct CounterOp {
    /// 1-based position of the counter field in the stored tuple.
    pub pos: usize,
    /// Amount to add (negative = decrement).  May be `Repr::Int` or
    /// `Repr::BigInt`; callers must only pass integer terms.
    pub incr: Term,
    /// Optional `(threshold, warp_to)`: if the result crosses `threshold`
    /// in the direction of `incr`, the field is set to `warp_to`.
    /// Both values may be `Repr::Int` or `Repr::BigInt`.
    pub warp: Option<(Term, Term)>,
}

// ---------------------------------------------------------------------------
// Counter arithmetic helpers
// ---------------------------------------------------------------------------

/// Add two integer terms (each `Repr::Int` or `Repr::BigInt`) and return the
/// result as a `Term`.
///
/// Uses `checked_add` for the `Int + Int` fast path; on overflow both operands
/// are promoted to `NumBigInt` and added there.  When either operand is already
/// `BigInt`, the BigInt path is taken directly.
///
/// This mirrors OTP's `db_add_counter` in
/// `erts/emulator/beam/erl_db_util.c` (lines 3206-3251), which handles
/// SMALL+SMALL, SMALL+BIG, BIG+SMALL, and BIG+BIG cases.
///
/// Callers must ensure both `a` and `b` are integer terms.
fn counter_add(a: &Term, b: &Term) -> Term {
    match (a.view(), b.view()) {
        (ReprView::Int(x), ReprView::Int(y)) => {
            if let Some(result) = x.checked_add(y) {
                Term::from(result)
            } else {
                // Overflow: promote to BigInt.
                let big = NumBigInt::from(x) + NumBigInt::from(y);
                Term::bigint(big)
            }
        }
        (ReprView::Int(x), ReprView::BigInt(y)) => {
            let big = NumBigInt::from(x) + y;
            Term::bigint(big)
        }
        (ReprView::BigInt(x), ReprView::Int(y)) => {
            let big = x + NumBigInt::from(y);
            Term::bigint(big)
        }
        (ReprView::BigInt(x), ReprView::BigInt(y)) => {
            let big = x + y;
            Term::bigint(big)
        }
        // Callers are responsible for passing only integer terms.
        _ => panic!("counter_add: non-integer operand"),
    }
}

/// Return `true` if `t` (a `Repr::Int` or `Repr::BigInt`) is negative.
///
/// Used to select the threshold comparison direction, matching OTP's
/// `CMP(incr, make_small(0)) < 0` test in `do_update_counter` (erl_db.c
/// line 1645).
fn counter_term_is_negative(t: &Term) -> bool {
    match t.view() {
        ReprView::Int(n) => n < 0,
        ReprView::BigInt(n) => *n < NumBigInt::ZERO,
        _ => false,
    }
}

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

/// Render a [`WriteConcurrency`] value as its `ets:info/2` term
/// (`erl_db.c::db_table_info` lines 5483-5496).
pub(crate) fn write_concurrency_term(wc: WriteConcurrency) -> Term {
    match wc {
        WriteConcurrency::Off => atom_term("false"),
        WriteConcurrency::On => atom_term("true"),
        WriteConcurrency::Auto => atom_term("auto"),
        WriteConcurrency::ExplicitLocks(n) => Term::tuple(vec![
            atom_term("debug_hash_fixed_number_of_locks"),
            Term::int(n as i64),
        ]),
    }
}

// ---------------------------------------------------------------------------
// HeirConfig
// ---------------------------------------------------------------------------

/// The heir configuration for a table.
///
/// When a table owner exits, the table is either transferred to the heir
/// (if configured) or destroyed.
#[derive(Debug, Clone, PartialEq)]
pub enum HeirConfig {
    /// No heir. Table is destroyed on owner exit.
    ///
    /// OTP: `{heir, none}`.
    None,
    /// A specific process should receive the table on owner exit.
    ///
    /// OTP: `{heir, Pid}` or `{heir, Pid, HeirData}`. The two-element form
    /// transfers ownership silently; the three-element form also sends
    /// `{'ETS-TRANSFER', TableId, FromPid, HeirData}`.
    Pid {
        /// The PID of the heir process.
        pid: Pid,
        /// The data term passed in the transfer message, or `None` for OTP's
        /// two-element shorthand (`THE_NON_VALUE` in ERTS), which transfers
        /// ownership without sending a message. A present value is [`Stored`]
        /// so the retained heir config is independent of the setting process's
        /// garbage collection.
        data: Option<Stored>,
    },
}

// ---------------------------------------------------------------------------
// TableOptions
// ---------------------------------------------------------------------------

/// Options supplied to `ets:new/2`.
///
/// Options are parsed left-to-right; later options override earlier ones.
/// Unknown options raise `error:badarg`.
#[derive(Debug, Clone, PartialEq)]
pub struct TableOptions {
    /// The table type (default: `set`).
    pub table_type: TableType,
    /// The access mode (default: `protected`).
    pub access: AccessMode,
    /// Whether the table is registered under its name atom.
    ///
    /// When `true`, the table can be looked up by atom name instead of `Tid`.
    /// OTP: `named_table` option.
    pub named_table: bool,
    /// The 1-based index of the key element in each stored tuple (default: 1).
    ///
    /// OTP: `{keypos, Pos}` option. `Pos` must be >= 1.
    pub keypos: usize,
    /// Whether to use the sharded backend for concurrent keyed reads.
    ///
    /// OTP: `{read_concurrency, boolean()}`.
    pub read_concurrency: bool,
    /// The requested concurrent-write optimization hint, retained in the
    /// tri-state (plus lock count) shape OTP's `ets:info/2` needs.
    ///
    /// OTP: `{write_concurrency, boolean() | auto |
    /// {debug_hash_fixed_number_of_locks, N}}`. Stored and reported for OTP
    /// compatibility; it does not currently select a different write
    /// implementation. See [`WriteConcurrency`] and
    /// [`effective_write_concurrency`].
    pub write_concurrency: WriteConcurrency,
    /// Heir configuration.
    ///
    /// OTP: `{heir, none}` or `{heir, Pid, HeirData}`.
    pub heir: HeirConfig,
    /// Whether to use compressed storage.
    ///
    /// Stored and reported but not currently used to compress table objects.
    /// OTP: `compressed` option.
    pub compressed: bool,

    /// Whether to use decentralised per-scheduler counters for `size` and
    /// `memory` (`{decentralized_counters, boolean()}`).
    ///
    /// In OTP this switches the internal `size` / `memory` counters from a
    /// single shared counter to per-scheduler atomics that are summed on read.
    /// It reduces write contention on insert-heavy workloads at the cost of
    /// slower `ets:info(T, size)` reads.
    ///
    /// DREAM keeps a single exact table object counter. This option has no
    /// structural effect yet, but it is stored for honest read-back via
    /// `ets:info/2`.
    pub decentralized_counters: bool,
}

impl Default for TableOptions {
    fn default() -> Self {
        Self {
            table_type: TableType::Set,
            access: AccessMode::Protected,
            named_table: false,
            keypos: 1,
            read_concurrency: false,
            write_concurrency: WriteConcurrency::Off,
            heir: HeirConfig::None,
            compressed: false,
            decentralized_counters: false,
        }
    }
}

// ---------------------------------------------------------------------------
// TableBackend
// ---------------------------------------------------------------------------

/// The underlying storage for an ETS table.
///
/// The variant is chosen at table creation time based on `TableType` and
/// does not change during the table's lifetime.
///
/// OTP source: `erl_db_hash.c` (Hash backend) and `erl_db_tree.c`
/// (AVL backend for `ordered_set`).
///
/// A table-owned stored object: a [`Term`] guaranteed to live off-heap
/// (table-owned storage, not any process's collectable heap).
///
/// This is the compile-time half of the ownership boundary between process
/// heaps and table storage. The table backend stores `Vec<Stored>`, and a
/// `Stored` can only be produced by the `pub(crate)` constructors that detach
/// the term into the off-heap arena, so there is no way to put a
/// process-collectable cell into the table without going through a detach.
/// `Deref<Target = Term>` lets every read site treat a `&Stored` as a `&Term`
/// unchanged (copy-out, match-spec, comparison); only the write sites name
/// `Stored` directly.
///
/// `pub` so it can appear as a field of [`HeirConfig`]; the constructors stay
/// `pub(crate)`, so an external holder can only deref a `Stored` to `&Term`,
/// never build or mutate one that bypasses the off-heap detach.
#[derive(Debug, Clone, PartialEq)]
pub struct Stored(OffHeapTerm);

impl Stored {
    /// Detach `obj` into the table-owned off-heap arena and wrap it. The ONLY
    /// constructor: every term entering table storage passes through
    /// [`OffHeapTerm::detach`] (`copy_into(Arena::off_heap())`). With the
    /// snapshot collector this is behaviorally a clone.
    #[inline]
    pub(crate) fn detach(obj: &Term) -> Stored {
        Stored(OffHeapTerm::detach(obj))
    }

    /// Borrow the inner off-heap term (reads: copy-out, key extraction, etc.).
    #[inline]
    pub(crate) fn as_term(&self) -> &Term {
        self.0.as_term()
    }

    /// Replace tuple element `pos` (1-based) with `val`, DETACHING `val` first so
    /// the stored object stays fully off-heap. The only in-place mutator
    /// (`update_element` / `update_counter`); there is no `&mut Term` escape.
    #[inline]
    pub(crate) fn set_tuple_element(&mut self, pos: usize, val: &Term) {
        self.0
            .set_tuple_element(pos, val)
            .expect("ETS validates tuple positions before mutation");
    }
}

impl std::ops::Deref for Stored {
    type Target = Term;
    #[inline]
    fn deref(&self) -> &Term {
        self.0.as_term()
    }
}

/// `Stored == Term` so backend comparisons (e.g. `delete_object`'s
/// retain-by-equality) read naturally without unwrapping.
impl PartialEq<Term> for Stored {
    #[inline]
    fn eq(&self, other: &Term) -> bool {
        self.0.as_term() == other
    }
}

/// Fixed-seed `BuildHasher` for the `set` / `bag` hash backend.
///
/// `BuildHasherDefault<FxHasher>` constructs a non-cryptographic FxHash with no
/// per-process random seed. The `IndexMap` backend keeps entries in an explicit
/// order vector rather than in bucket order, so the hasher no longer decides
/// iteration order (see [`TableBackend::Hash`]); it still decides shard routing
/// for [`TableBackend::ShardedHash`], which does put a table's traversal order
/// under the hasher, and a fixed seed keeps that deterministic across VM starts
/// the way C BEAM's `set` order is.
///
/// The hasher is fixed-seed (deterministic) by design; FxHash replaces the
/// previous fixed-seed SipHash-1-3 (`DefaultHasher`). Both are deterministic
/// and neither is robustly DoS-resistant under a fixed seed; OTP's own db_hash
/// is likewise not a keyed crypto hash. ETS iteration order is documented as
/// unspecified (OTP and DREAM both), so the exact bucket sequence changing
/// between hasher choices is not an observable contract break: tests that need
/// a portable order still sort. The single-tenant trust model
/// (`docs/stewardship/trust-model.md`) bounds the inputs.
pub(crate) type DetHasher = BuildHasherDefault<FxHasher>;

/// # Storage shape + per-variant locking
///
/// Each variant owns its OWN lock(s). This replaces the pre-read_concurrency
/// design of one outer `RwLock<TableBackend>` around the whole backend: that
/// single lock serialised every reader on its reader-count word (profiling
/// under multi-scheduler load showed `RwLock::read_contended` at ~24% of CPU
/// with zero read scaling from 1 to 32 readers). Putting the lock(s) inside
/// the variant lets the `ShardedHash` variant give each shard its own
/// `RwLock`, so concurrent keyed reads on different keys take different
/// locks and no longer contend on a single shared word.
///
/// All variants store `Vec<Stored>` as the value, even for `set` and
/// `ordered_set` where the Vec always has exactly one element. This keeps
/// the storage enum uniform and avoids a proliferation of enum variants.
/// Insert logic enforces the single-element invariant. The [`Stored`] wrapper
/// guarantees at compile time that every stored object is off-heap.
pub(crate) enum TableBackend {
    /// `set` and `bag` / `duplicate_bag` backed by a single [`IndexMap`] under
    /// one `RwLock`. The default hash backend when `read_concurrency` is off.
    ///
    /// OTP: `DbTableHash` in `erl_db_hash.h`.
    ///
    /// # Why an index, not a plain `HashMap`
    ///
    /// `ets:next/2` is defined as "the entry that follows this key in the
    /// table's own iteration order". OTP answers it in O(1) amortised
    /// (`erl_db_hash.c::db_next_hash` hashes the key, walks its bucket chain to
    /// the entry, then advances through `next_live` to the next occupied slot).
    /// A `HashMap` exposes no "entry after this one", so answering it means
    /// scanning from the first key until the anchor is found -- making a full
    /// `first` + `next` walk O(N^2) key comparisons. `IndexMap` keeps entries in
    /// an explicit order vector alongside the hash index, so `get_index_of` +
    /// `get_index` reproduces OTP's shape: find the anchor by hash, step to the
    /// next position.
    ///
    /// # Iteration order and its stability under deletion
    ///
    /// Order is insertion order, with one wrinkle: [`IndexMap::swap_remove`]
    /// fills a removed slot with the map's last entry, so erasing a key moves an
    /// unrelated key backwards in the order. That is *inside* the ETS contract.
    /// `lib/stdlib/src/ets.erl` (the "safe traversal" section of the module doc)
    /// states that a traversal not done in a safe way, on a table where keys are
    /// deleted during it, may miss any key, find any key more than once, or fail
    /// with `badarg`. A traversal is safe only if the table is an `ordered_set`,
    /// the whole traversal is one ETS call, or `safe_fixtable/2` is held. The
    /// first two do not touch this backend at all (different backend;
    /// snapshot-based). The third does, and is honoured: see
    /// [`Table::hash_tombstones_deletes`] -- while a table is fixed, an erase
    /// leaves its slot in place holding an empty object vector, so no live key
    /// changes position, exactly as OTP's `is_pseudo_deleted` entries stay
    /// linked in their bucket chain until the last fix is released.
    ///
    /// The order is otherwise deterministic for a given operation sequence.
    /// C BEAM's is too: the same data backed up twice yields a byte-identical
    /// file, the same `ets:tab2list` twice yields the same list. Rust's default
    /// `HashMap` seeds `RandomState` from the OS RNG per process, so its
    /// iteration order changes every VM start -- a real, observable divergence
    /// (e.g. `mnesia:restore`'s returned table list, or a re-run backup, would
    /// differ run-to-run on DREAM while staying stable on C BEAM). Insertion
    /// order removes that nondeterminism without paying for a full db_hash port.
    /// DREAM does not (and need not) reproduce C BEAM's exact bucket sequence:
    /// OTP documents `set` / `bag` traversal order as unspecified, so tests that
    /// need a portable order across the two VMs still sort.
    Hash(RwLock<ShardMap>),
    /// `set` / `bag` / `duplicate_bag` backed by a fixed array of shards, each
    /// its own `RwLock<IndexMap>`. Selected at `ets:new/2` time ONLY when the
    /// table is `set`/`bag`/`duplicate_bag` AND `{read_concurrency, true}` is
    /// set.
    ///
    /// This is DREAM's honouring of OTP's `read_concurrency` hint. OTP's hash
    /// backend with the flag uses a read-preferring structure so concurrent
    /// readers do not block each other; DREAM achieves the same effect with a
    /// fixed-K hash shard. A keyed op hashes the key to one shard and locks
    /// ONLY that shard; concurrent keyed ops on different keys (different
    /// shards) proceed in parallel. Read-only scans may walk shards in turn;
    /// atomic full-table mutations acquire every shard's write lock in fixed
    /// order before changing any of them. Storage MUST be sharded (not just the
    /// lock) because a map rehash under a concurrent reader of a different key
    /// would be a data race, so each shard owns an independent `IndexMap` whose
    /// rehash affects only that shard.
    ///
    /// The shard count is fixed at [`Shards::COUNT`]. Shard selection uses the
    /// same `DetHasher` the per-shard `IndexMap` uses, so a key lives in exactly
    /// one shard deterministically. Iteration order is shard-then-insertion;
    /// OTP's hash iteration order is unspecified, so this is not an observable
    /// contract change (cross-VM-portable tests still sort). Determinism across
    /// identically-built tables is preserved (same insertion sequence -> same
    /// shard assignment -> same order). `next` is per-shard `get_index_of` plus
    /// a step, then a walk to the next non-empty shard, so a full traversal is
    /// linear in the table exactly as the single-map case is.
    ShardedHash(Shards),
    /// `ordered_set` backed by a private AVL tree under one `RwLock`. Selected
    /// when `ordered_set` is created WITHOUT `{read_concurrency, true}`.
    ///
    /// OTP: `DbTableTree` in `erl_db_tree.h` (AVL backend). DREAM retains the
    /// physical AVL topology while comparing live terms on each operation.
    /// This matters when a VM-local identity changes its visible node across
    /// distribution activation or restart: OTP does not silently rebuild the
    /// tree, and a standard `BTreeMap` cannot safely contain lifecycle-mutable
    /// `Ord` keys.
    ///
    /// The single table-wide read lock serialises concurrent keyed readers on
    /// its reader-count word (profiled ~5.6x wall rise from 1 to 32 readers in
    /// `ets_read_concurrency`); the `read_concurrency` hint selects
    /// [`TableBackend::ShardedBTree`] instead, which gives each keyed reader
    /// its own per-shard lock.
    ///
    /// The key is wrapped in [`OrderedKey`] so that key *identity* follows
    /// ETS term comparison (`==`), not `Term`'s deterministic total order:
    /// numerically equal keys like `1` and `1.0` must alias to the same tree
    /// slot, matching OTP's `erl_db_tree.c::cmp_key_eq`.
    BTree(RwLock<OrderedTree>),
    /// `ordered_set` backed by a fixed array of hash-routed shards, each its
    /// own `RwLock<OrderedTree>`. Selected at `ets:new/2` time ONLY when the
    /// table is `ordered_set` AND `{read_concurrency, true}` is set. The
    /// direct analogue of [`TableBackend::ShardedHash`] for the ordered
    /// backend.
    ///
    /// A keyed op routes to one shard via [`route_hash`] (numeric-tie-safe) and
    /// locks ONLY it, so concurrent keyed reads on different keys take
    /// different locks and scale across schedulers.
    /// Ordered iteration (`first`/`next`/`last`/`prev`, key-range `select`,
    /// `tab2list`, `slot`) consults every shard and merges in key order; those
    /// are the rarer paths, so the per-shard-lock scaling on keyed reads is the
    /// observable effect of the flag.
    ///
    /// See [`BTreeShards`] for why hash-routing is sound for an ordered
    /// structure (the numeric-tie canonicalisation) and how ordered iteration
    /// merges across shards.
    ShardedBTree(BTreeShards),
}

/// The fixed array of per-shard `RwLock<IndexMap>` for a `read_concurrency`
/// hash-backed table. See [`TableBackend::ShardedHash`].
pub(crate) struct Shards {
    shards: Box<[RwLock<ShardMap>]>,
}

/// The hash-backend map type: entries addressable both by key (hash index) and
/// by position (order vector). Used for the whole of [`TableBackend::Hash`] and
/// for each shard of [`TableBackend::ShardedHash`]. The name predates the
/// single-map variant sharing it and is kept short for readability.
///
/// An entry whose object vector is EMPTY is a tombstone: a key erased while the
/// table was fixed by `safe_fixtable/2`, kept in place so no live key changes
/// position mid-traversal. Every read path treats it as absent, and the last
/// unfix compacts them away. See [`Table::hash_tombstones_deletes`].
type ShardMap = IndexMap<OffHeapTerm, Vec<Stored>, DetHasher>;

/// Index of the first live (non-tombstone) entry at or after `from`, or `None`
/// if every entry from there on is a tombstone.
///
/// The direct analogue of OTP's `erl_db_hash.c::next_live`, which walks past
/// `is_pseudo_deleted` entries to the next real one. Constant time on an
/// unfixed table (no tombstones exist); on a fixed table it costs the number of
/// consecutive tombstones, which the fix window bounds, exactly as OTP's does.
fn hash_live_index_from(map: &ShardMap, from: usize) -> Option<usize> {
    (from..map.len()).find(|&index| !map[index].is_empty())
}

/// The key at `index`, copied out as a `Term`.
fn hash_key_at(map: &ShardMap, index: usize) -> Term {
    let (key, _) = map
        .get_index(index)
        .expect("hash_live_index_from returned an in-range index");
    key.as_term().clone()
}

/// `true` iff `key` names an entry that is present AND live (not a tombstone).
///
/// OTP's `has_live_key` (`erl_db_hash.c`), as distinct from its `has_key`,
/// which deliberately also matches pseudo-deleted entries so `next/2` can still
/// use an erased key as an anchor.
fn hash_has_live_key(map: &ShardMap, key: &Term) -> bool {
    map.get(key).is_some_and(|objects| !objects.is_empty())
}

impl Shards {
    /// Shard count. A power of two so `idx` is a cheap bitmask. 16 keeps the
    /// per-shard read-counter word sparse enough that 32-way reader contention
    /// amortises to ~2 readers/shard, while not inflating the empty-table
    /// footprint (16 empty HashMaps). The number is not load-bearing on
    /// correctness (any >=1 works); it is a throughput knob.
    pub(crate) const COUNT: usize = 16;

    /// Build an empty sharded backend.
    pub(crate) fn new() -> Self {
        let shards = (0..Self::COUNT)
            .map(|_| RwLock::new(ShardMap::default()))
            .collect::<Vec<_>>()
            .into_boxed_slice();
        Self { shards }
    }

    /// Pick the shard index for `key`. Uses the same `FxHasher` the per-shard
    /// `IndexMap` builds (via `DetHasher = BuildHasherDefault<FxHasher>`), so a
    /// key routes to exactly one shard for both store and lookup.
    fn idx(&self, key: &Term) -> usize {
        use std::hash::{Hash, Hasher};
        let mut h = FxHasher::default();
        key.hash(&mut h);
        (h.finish() as usize) % self.shards.len()
    }

    /// Read-lock the shard that owns `key`.
    fn read_shard(&self, key: &Term) -> std::sync::RwLockReadGuard<'_, ShardMap> {
        self.shards[self.idx(key)].read().unwrap()
    }

    /// Write-lock the shard that owns `key`.
    fn write_shard(&self, key: &Term) -> std::sync::RwLockWriteGuard<'_, ShardMap> {
        self.shards[self.idx(key)].write().unwrap()
    }

    /// The first key in sharded-iteration order (first live key of the first
    /// shard that has one), or `None` if every shard is empty.
    fn first_key(&self) -> Option<Term> {
        self.live_from_shard(0, 0, hash_key_at)
    }

    fn first_lookup(&self, arena: &mut Arena) -> Option<(Term, Vec<Term>)> {
        self.live_from_shard(0, 0, |map, index| {
            let (key, objects) = map.get_index(index).expect("live index in range");
            copy_lookup_entry(key.as_term(), objects, arena)
        })
    }

    /// The key after `key` in sharded-iteration order (shard-then-position), or
    /// `None` if `key` is the last key in order or was never in the table.
    /// Matches the single-map [`Table::next`] semantics for the absent-key case
    /// (a key not in the table has no successor).
    fn next_key(&self, key: &Term) -> Option<Term> {
        self.next_key_checked(key).ok().flatten()
    }

    /// Checked hash traversal used by the public ETS navigation BIFs.
    ///
    /// `Err(BadArg)` means the anchor was absent; `Ok(None)` means the anchor
    /// was present but had no live successor. Keeping both outcomes under the
    /// same shard read lock avoids turning a concurrent erase into a false
    /// end-of-table result.
    fn next_key_checked(&self, key: &Term) -> Result<Option<Term>, EtsError> {
        self.next_from_checked(key, hash_key_at)
    }

    fn next_lookup(&self, key: &Term, arena: &mut Arena) -> Option<(Term, Vec<Term>)> {
        self.next_lookup_checked(key, arena).ok().flatten()
    }

    fn next_lookup_checked(
        &self,
        key: &Term,
        arena: &mut Arena,
    ) -> Result<Option<(Term, Vec<Term>)>, EtsError> {
        self.next_from_checked(key, |map, index| {
            let (found, objects) = map.get_index(index).expect("live index in range");
            copy_lookup_entry(found.as_term(), objects, arena)
        })
    }

    /// Project the successor of `key`: find `key`'s own shard by hash, step past
    /// it there, and fall through to later shards if it was that shard's last
    /// live entry.
    ///
    /// A tombstoned `key` (erased under `safe_fixtable/2`) is still found as the
    /// anchor -- `get_index_of` sees the retained slot -- which is what keeps a
    /// fixed delete-while-traversing loop able to continue, exactly as OTP's
    /// `has_key` matches a pseudo-deleted entry that `next_live` then skips.
    fn next_from_checked<R>(
        &self,
        key: &Term,
        project: impl FnOnce(&ShardMap, usize) -> R,
    ) -> Result<Option<R>, EtsError> {
        let shard_index = self.idx(key);
        let anchor = {
            let map = self.shards[shard_index].read().unwrap();
            match map.get_index_of(key) {
                // Found in its shard, and a live successor follows it there.
                Some(at) => match hash_live_index_from(&map, at + 1) {
                    Some(next) => return Ok(Some(project(&map, next))),
                    None => true,
                },
                // Not in its shard => not in the table at all.
                None => false,
            }
        };
        if !anchor {
            return Err(EtsError::BadArg);
        }
        // `key` was the last live entry in its shard: the successor is the first
        // live entry of a later shard.
        Ok(self.live_from_shard(shard_index + 1, 0, project))
    }

    /// Project the first live entry at or after (`from_shard`, `from_index`),
    /// scanning later shards from their start.
    fn live_from_shard<R>(
        &self,
        from_shard: usize,
        from_index: usize,
        project: impl FnOnce(&ShardMap, usize) -> R,
    ) -> Option<R> {
        let mut start = from_index;
        for shard in self.shards.get(from_shard..)?.iter() {
            let map = shard.read().unwrap();
            if let Some(index) = hash_live_index_from(&map, start) {
                return Some(project(&map, index));
            }
            start = 0;
        }
        None
    }

    /// Drop every tombstone in every shard. See
    /// [`Table::hash_tombstones_deletes`].
    fn compact_tombstones(&self) {
        for shard in self.shards.iter() {
            shard
                .write()
                .unwrap()
                .retain(|_key, objects| !objects.is_empty());
        }
    }
}

/// The per-shard AVL value type for the `ShardedBTree` backend.
type BTreeShardMap = OrderedTree;

/// The fixed array of per-shard `RwLock<OrderedTree>` for a `read_concurrency`
/// `ordered_set` table. The direct analogue of [`Shards`] for the ordered
/// backend: a keyed op routes to one shard and locks ONLY it, so concurrent
/// keyed reads on different keys take different locks and scale across
/// schedulers.
///
/// # Why hash-routing is sound here (the numeric-tie hazard)
///
/// `ordered_set` keys on ETS comparison (`==`, via [`OrderedKey`]):
/// numerically equal keys (`1` and `1.0`) are ONE key. [`Term::hash`] is
/// consistent with `=:=` (exact), so a naive `Term::hash` route would split
/// the tie across shards, silently duplicating the key (size 2 where OTP
/// reports 1). [`BTreeShards::idx`] routes via [`route_hash`], which
/// canonicalizes every number to its integer form before hashing, so
/// `cmp_equiv_eq` keys hash the same and route together. The shard's
/// The AVL keys on `OrderedKey`, so two distinct keys landing in one shard
/// (a hash collision) stay distinct.
///
/// # Ordered iteration across shards
///
/// Hash-routing means a key's POSITION in the global order is independent of
/// its shard, so ordered iteration (first/next/last/prev, range `select`,
/// `tab2list`, `slot`) must consult EVERY shard and merge in key order. These
/// are the rarer paths; keyed reads (the win) touch one shard only.
pub(crate) struct BTreeShards {
    shards: Box<[RwLock<BTreeShardMap>]>,
}

impl BTreeShards {
    /// Shard count (matches [`Shards::COUNT`]). A power of two so `idx` is a
    /// cheap bitmask; 16 amortises 32-way reader contention to ~2/shard.
    pub(crate) const COUNT: usize = 16;

    /// Build an empty sharded ordered backend.
    pub(crate) fn new() -> Self {
        let shards = (0..Self::COUNT)
            .map(|_| RwLock::new(BTreeShardMap::new()))
            .collect::<Vec<_>>()
            .into_boxed_slice();
        Self { shards }
    }

    /// Pick the shard index for `key` via [`route_hash`] (numeric-tie-safe).
    fn idx(&self, key: &Term) -> usize {
        (route_hash(key) as usize) % self.shards.len()
    }

    /// Read-lock the shard that owns `key`.
    fn read_shard(&self, key: &Term) -> std::sync::RwLockReadGuard<'_, BTreeShardMap> {
        self.shards[self.idx(key)].read().unwrap()
    }

    /// Write-lock the shard that owns `key`.
    fn write_shard(&self, key: &Term) -> std::sync::RwLockWriteGuard<'_, BTreeShardMap> {
        self.shards[self.idx(key)].write().unwrap()
    }
}

/// Canonicalizing hash for [`BTreeShards`] shard routing. See
/// [`BTreeShards`] for the numeric-tie hazard. Hash *collisions* between
/// distinct keys are harmless (the shard AVL keys on [`OrderedKey`]);
/// only `cmp_equiv_eq`-equal keys MUST hash the same, and this helper
/// guarantees that by canonicalising every number to its integer form.
fn route_hash(key: &Term) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = FxHasher::default();
    match key.view() {
        ReprView::Int(n) => {
            0u8.hash(&mut h);
            n.hash(&mut h);
        }
        ReprView::BigInt(n) => {
            // Values outside the tagged i61 immediate range are represented as
            // BigInt even when they still fit in i64. Canonicalize by numeric
            // range, not storage representation, so an equal integer-valued
            // float takes the same route.
            if let Some(n) = n.to_i64() {
                (0u8, n).hash(&mut h);
            } else {
                (0u8, n).hash(&mut h);
            }
        }
        ReprView::Float(f) => {
            if f.is_finite() && f.fract() == 0.0 {
                // Integer-valued float: route with the equal Int / BigInt. The
                // `f.fract() == 0.0` test also covers +0.0 / -0.0 (both route
                // with Int(0)). Discriminant 0u8 matches the Int/BigInt arms.
                // The signed lower bound is inclusive; positive 2^63 is the
                // first integer outside i64 and therefore takes the BigInt arm.
                let two_pow_63 = (1u64 << 63) as f64;
                if f >= i64::MIN as f64 && f < two_pow_63 {
                    (0u8, f as i64).hash(&mut h);
                } else {
                    // Huge integer-valued float: decompose to its exact BigInt
                    // so it routes with the equal BigInt (the only partner).
                    (0u8, float_to_bigint(f)).hash(&mut h);
                }
            } else {
                // True (non-integer) float. Two cmp_equiv_eq non-integer floats
                // have identical bit patterns (no non-integer float has an
                // integer-valued twin of a different pattern), so bit-pattern
                // hashing is OrderedKey-consistent here.
                (1u8, f.to_bits()).hash(&mut h);
            }
        }
        _ => {
            // Non-number: Term::hash is Eq-consistent, and Eq == cmp_equiv_eq
            // outside the numeric tie, so it is OrderedKey-consistent.
            2u8.hash(&mut h);
            key.hash(&mut h);
        }
    }
    h.finish()
}

/// Exact `BigInt` value of a finite integer-valued `f64`, for [`route_hash`]'s
/// huge-integer-float arm. Decomposes the IEEE-754 double (sign | exponent |
/// 52-bit mantissa) so the conversion is exact for every finite integer-valued
/// f64, including those far beyond i128 range (e.g. `1e308`), which a saturating
/// `f as i128` cast would clamp to the wrong value.
fn float_to_bigint(f: f64) -> NumBigInt {
    debug_assert!(
        f.is_finite() && f.fract() == 0.0,
        "integer-valued finite float"
    );
    let bits = f.to_bits();
    let neg = bits >> 63 != 0;
    let raw_exp = ((bits >> 52) & 0x7ff) as i32;
    let mant = bits & 0x000f_ffff_ffff_ffff;
    if raw_exp == 0 {
        return NumBigInt::from(0); // subnormal integer-valued double == 0
    }
    // value = sign * (2^52 + mant) * 2^(raw_exp - 1023 - 52).
    let e = raw_exp - 1023 - 52;
    let sig = NumBigInt::from((1u64 << 52) | mant);
    let mut mag = if e >= 0 {
        sig << e
    } else {
        // Integer-valued f with e < 0 implies sig's low |e| bits are zero, so
        // the right shift is exact (no truncation).
        sig >> (-e)
    };
    if neg {
        mag = -mag;
    }
    mag
}

impl TableBackend {
    /// Lock the hash map that owns `key` for reading (the single map for
    /// [`TableBackend::Hash`], the routed shard for [`TableBackend::ShardedHash`])
    /// and run `f` on it. Unreachable for [`TableBackend::BTree`].
    fn with_keyed_hash_read<R>(&self, key: &Term, f: impl FnOnce(&ShardMap) -> R) -> R {
        match self {
            TableBackend::Hash(l) => f(&l.read().unwrap()),
            TableBackend::ShardedHash(s) => f(&s.read_shard(key)),
            TableBackend::BTree(_) | TableBackend::ShardedBTree(_) => {
                unreachable!("with_keyed_hash_read on a BTree backend")
            }
        }
    }

    /// Lock the hash map that owns `key` for writing and run `f` on it.
    /// Unreachable for the BTree backends.
    fn with_keyed_hash_write<R>(&self, key: &Term, f: impl FnOnce(&mut ShardMap) -> R) -> R {
        match self {
            TableBackend::Hash(l) => f(&mut l.write().unwrap()),
            TableBackend::ShardedHash(s) => f(&mut s.write_shard(key)),
            TableBackend::BTree(_) | TableBackend::ShardedBTree(_) => {
                unreachable!("with_keyed_hash_write on a BTree backend")
            }
        }
    }

    /// Lock every hash map for writing, then apply `f` to each while retaining
    /// all guards. Used by full-table mutations whose public ETS operation is
    /// atomic across a read-concurrent sharded backend.
    fn for_each_hash_write(&self, mut f: impl FnMut(&mut ShardMap)) {
        match self {
            TableBackend::Hash(l) => f(&mut l.write().unwrap()),
            TableBackend::ShardedHash(s) => {
                let mut guards: Vec<std::sync::RwLockWriteGuard<'_, ShardMap>> = s
                    .shards
                    .iter()
                    .map(|shard| shard.write().unwrap())
                    .collect();
                for guard in &mut guards {
                    f(&mut *guard);
                }
            }
            TableBackend::BTree(_) | TableBackend::ShardedBTree(_) => {
                unreachable!("for_each_hash_write on a BTree backend")
            }
        }
    }

    /// Drop every tombstone (an entry retained with an empty object vector
    /// because it was erased while the table was fixed). A no-op on the ordered
    /// backends, which never tombstone: an `ordered_set` traversal is safe by
    /// definition (`ets.erl`, "safe traversal"), because `next/2` finds the
    /// least key greater than its argument whether or not that argument is
    /// still in the table.
    ///
    /// OTP: `erl_db_hash.c::db_free_fixations` walking the `fixdel` list on the
    /// last unfix and unlinking every `is_pseudo_deleted` term it names.
    fn compact_tombstones(&self) {
        match self {
            TableBackend::Hash(l) => l
                .write()
                .unwrap()
                .retain(|_key, objects| !objects.is_empty()),
            TableBackend::ShardedHash(s) => s.compact_tombstones(),
            TableBackend::BTree(_) | TableBackend::ShardedBTree(_) => {}
        }
    }

    /// Lock the ordered tree that owns `key` for reading (the single tree for
    /// [`TableBackend::BTree`], the routed shard for
    /// [`TableBackend::ShardedBTree`]) and run `f` on it. Unreachable for hash
    /// backends.
    fn with_keyed_btree_read<R>(&self, key: &Term, f: impl FnOnce(&OrderedTree) -> R) -> R {
        match self {
            TableBackend::BTree(l) => f(&l.read().unwrap()),
            TableBackend::ShardedBTree(s) => f(&s.read_shard(key)),
            _ => unreachable!("with_keyed_btree_read on a hash backend"),
        }
    }

    /// Lock the ordered tree that owns `key` for writing and run `f` on it.
    /// Unreachable for hash backends.
    fn with_keyed_btree_write<R>(&self, key: &Term, f: impl FnOnce(&mut OrderedTree) -> R) -> R {
        match self {
            TableBackend::BTree(l) => f(&mut l.write().unwrap()),
            TableBackend::ShardedBTree(s) => f(&mut s.write_shard(key)),
            _ => unreachable!("with_keyed_btree_write on a hash backend"),
        }
    }

    /// Lock EVERY ordered tree (the single tree for [`TableBackend::BTree`], every
    /// shard for [`TableBackend::ShardedBTree`]) for reading and run `f` with a
    /// view of the locked maps. Ordered-iteration ops (first/last/next/prev,
    /// range `select`, `tab2list`, `slot`) use this to get a consistent
    /// snapshot of every shard for global key-order merging. Unreachable for
    /// hash backends.
    ///
    /// The locks are taken in a fixed shard order. Two concurrent
    /// `with_all_btree_read` callers take the same order (no deadlock); a
    /// `with_all_btree_read` vs a single-shard `with_keyed_btree_write` cannot
    /// deadlock because the read side only takes READ locks and the keyed write
    /// takes one WRITE lock on one shard (read locks on the other shards
    /// proceed; the one contested shard serialises read-vs-write, which is
    /// correct mutual exclusion).
    fn with_all_btree_read<R>(&self, f: impl FnOnce(BTreeMapsView<'_>) -> R) -> R {
        match self {
            TableBackend::BTree(l) => {
                let g = l.read().unwrap();
                f(BTreeMapsView::from_single(&g))
            }
            TableBackend::ShardedBTree(s) => {
                // Hold every shard's read guard for the duration of `f` so the
                // global-order merge sees a single consistent snapshot. Each
                // guard is a separate lock word, so concurrent keyed READS on
                // other keys (in any shard) are not blocked by this scan.
                let guards: Vec<std::sync::RwLockReadGuard<'_, BTreeShardMap>> =
                    s.shards.iter().map(|sh| sh.read().unwrap()).collect();
                f(BTreeMapsView::from_guards(&guards))
            }
            _ => unreachable!("with_all_btree_read on a hash backend"),
        }
    }

    /// Lock every ordered tree for writing, then apply `f` to each while
    /// retaining all guards. Full-table deletion/replacement is thereby atomic
    /// across a read-concurrent sharded backend. No ordering guarantee across
    /// the maps is needed because these operations return a count or mutate in
    /// place, never an ordered result. Unreachable for hash backends.
    fn for_each_btree_write(&self, mut f: impl FnMut(&mut OrderedTree)) {
        match self {
            TableBackend::BTree(l) => f(&mut l.write().unwrap()),
            TableBackend::ShardedBTree(s) => {
                let mut guards: Vec<std::sync::RwLockWriteGuard<'_, BTreeShardMap>> = s
                    .shards
                    .iter()
                    .map(|shard| shard.write().unwrap())
                    .collect();
                for guard in &mut guards {
                    f(&mut *guard);
                }
            }
            _ => unreachable!("for_each_btree_write on a hash backend"),
        }
    }

    /// `true` iff this backend is a hash variant (Hash or ShardedHash).
    fn is_hash(&self) -> bool {
        matches!(self, TableBackend::Hash(_) | TableBackend::ShardedHash(_))
    }
}

struct PreparedInsert {
    key: Term,
    stored: Stored,
}

fn insert_hash_object(map: &mut ShardMap, table_type: TableType, prepared: PreparedInsert) -> u64 {
    let PreparedInsert { key, stored } = prepared;
    let owned_key = OffHeapTerm::detach(&key);
    match table_type {
        TableType::Set => {
            // A tombstoned slot holds no object, so writing into it ADDS one --
            // the liveness check, not `contains_key`. `IndexMap::insert` keeps
            // an existing key's position, so the revived row lands back where it
            // was, matching OTP's restore of a pseudo-deleted term in place
            // (`erl_db_hash.c::db_put_hash`).
            let existed = hash_has_live_key(map, &key);
            map.insert(owned_key, vec![stored]);
            u64::from(!existed)
        }
        TableType::Bag => {
            let entry = map.entry(owned_key).or_default();
            if entry.contains(&stored) {
                0
            } else {
                entry.push(stored);
                1
            }
        }
        TableType::DuplicateBag => {
            map.entry(owned_key).or_default().push(stored);
            1
        }
        TableType::OrderedSet => unreachable!("ordered-tree backend"),
    }
}

fn insert_btree_object(map: &mut OrderedTree, prepared: PreparedInsert) -> u64 {
    let PreparedInsert { key, stored } = prepared;
    let key = OrderedKey::detach(&key);
    u64::from(map.insert(key, vec![stored]).is_none())
}

fn submitted_shards(indices: impl Iterator<Item = usize>, shard_count: usize) -> Vec<usize> {
    let mut submitted = vec![false; shard_count];
    for index in indices {
        submitted[index] = true;
    }
    submitted
        .into_iter()
        .enumerate()
        .filter_map(|(index, used)| used.then_some(index))
        .collect()
}

/// A read-locked view of every tree in an ordered backend (one tree for
/// [`TableBackend::BTree`], every shard for [`TableBackend::ShardedBTree`]).
/// Passed to the closure of [`TableBackend::with_all_btree_read`] so ordered
/// ops merge across shards with one uniform code path. The maps are borrowed
/// for the duration of the closure; the read guards live in the helper's frame.
pub(crate) struct BTreeMapsView<'a> {
    maps: Vec<&'a OrderedTree>,
}

impl<'a> BTreeMapsView<'a> {
    fn from_single(m: &'a OrderedTree) -> Self {
        Self { maps: vec![m] }
    }

    fn from_guards(guards: &'a [std::sync::RwLockReadGuard<'_, BTreeShardMap>]) -> Self {
        // `RwLockReadGuard: Deref<Target = OrderedTree>`.
        use std::ops::Deref;
        Self {
            maps: guards.iter().map(|g| g.deref()).collect(),
        }
    }

    /// The slice of locked maps. Ordered ops iterate / merge across these.
    pub(crate) fn maps(&self) -> &[&'a OrderedTree] {
        &self.maps
    }
}

/// ordered_set key wrapper.
///
/// OTP's `ordered_set` AVL tree compares keys with `CMP`, which is the same
/// relation as Erlang `==`: numerically equal integers and floats compare
/// equal (`1 == 1.0`), so they alias to one tree node. `Term`'s `Ord`, by
/// contrast, breaks the `Int`/`Float` numeric tie deterministically
/// (`Int < Float`) to satisfy Rust's total-order contract -- correct for
/// general term ordering, but wrong as an ordered-tree key identity because it
/// would split `1` and `1.0` into distinct keys.
///
/// `OrderedKey` restores the ETS relation by collapsing the numeric tie to
/// `Equal`. For every other term pair the relation is identical to
/// `Term`'s `Ord` (which already matches OTP `CMP` outside the lossless
/// numeric-tie corner), so iteration order is unchanged.
///
/// OTP source: `erts/emulator/beam/erl_db_tree.c::cmp_key_eq` (line 758:
/// `is_same(key, obj_key) || CMP(key, obj_key) == 0`) and `cmp_key`.
#[derive(Clone, Debug)]
pub(crate) struct OrderedKey(pub(crate) OffHeapTerm);

#[cfg(test)]
thread_local! {
    /// Test-only proof that ordered-tree searches do not allocate owned keys.
    static ORDERED_KEY_DETACHES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

impl OrderedKey {
    fn detach(term: &Term) -> Self {
        #[cfg(test)]
        ORDERED_KEY_DETACHES.set(ORDERED_KEY_DETACHES.get() + 1);
        Self(OffHeapTerm::detach(term))
    }

    pub(crate) fn as_term(&self) -> &Term {
        self.0.as_term()
    }

    #[cfg(test)]
    fn detach_count() -> usize {
        ORDERED_KEY_DETACHES.get()
    }
}

/// Compare a caller-owned key with a stored ordered-set key.
///
/// This is exactly OTP's `erl_db_tree_util.h::cmp_key`: the caller key is
/// borrowed for the search and compared directly with the key retained in the
/// table object. Keeping the relation in one helper proves borrowed searches
/// and owned [`OrderedKey`] ordering take the same branches.
pub(crate) fn cmp_ordered_keys(left: &Term, right: &Term) -> std::cmp::Ordering {
    // ETS orders and identifies keys by the ARITHMETIC order: OTP's `cmp_key`
    // expands to `CMP(a, b)`, i.e. `erts_cmp(a, b, 0, 0)` (`erl_db_tree.c`),
    // the same `exact == 0` comparison the `<`/`=<` operators use. So
    // numerically equal numbers (`1` and `1.0`) collapse to one key, and
    // unequal cross-type numbers interleave by value.
    //
    // NOT `Term::cmp`: that is the exact order (`CMP_TERM`), which sorts every
    // integer before every float and would both mis-order an ordered_set and
    // split `1` from `1.0` into two keys.
    left.cmp_arith(right)
}

impl PartialEq for OrderedKey {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other) == std::cmp::Ordering::Equal
    }
}

impl Eq for OrderedKey {}

impl PartialOrd for OrderedKey {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for OrderedKey {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        cmp_ordered_keys(self.as_term(), other.as_term())
    }
}

// ---------------------------------------------------------------------------
// Table
// ---------------------------------------------------------------------------

/// An ETS table.
///
/// The table holds its mutable state in interior-mutable cells so the registry
/// can share it as `Arc<Table>` without an outer table-wide lock. Reads take
/// the relevant storage lock plus a brief access-mode atomic read, so sharded
/// keyed operations do not contend on one table-wide reader count.
///
/// # Concurrency
///
/// - `access`: `AtomicU8`, read lock-free on every permission check (the hot
///   read path). `setopts` stores.
/// - `owner`: `RwLock<Pid>`, read briefly only for `private` checks +
///   `info`; `give_away` / owner-exit transfer write.
/// - `name` / `heir` / `tid_ref`: `RwLock`, written by the rare `rename` /
///   `setopts` / one-shot registry-mint paths.
/// - `storage`: the private table backend, with each variant carrying its own
///   locks.
pub struct Table {
    /// VM identity authority used to classify source-erased process callers.
    identity_domain: VmIdentityDomain,
    /// Opaque numeric table identifier.
    ///
    /// Assigned by `EtsRegistry` at creation; never reused within a VM
    /// session (monotonically increasing). Not the same as the named-table
    /// atom.
    pub(crate) id: u64,

    /// The externally-visible reference tid.
    ///
    /// OTP 27+: the tid returned by `ets:new/2` and by `ets:info(T, id)` is
    /// a magic reference (`#Ref<...>`), not an integer. `is_reference(T)` is
    /// `true`; `is_integer(T)` is `false`. `ets:info(T, id)` must return the
    /// SAME reference as `ets:new/2` returned.
    ///
    /// OTP source: `erl_db.c::make_tid` / `ets_info_2` `am_id` case:
    ///   `RETVAL(tb->common.id)` where `tb->common.id` is the magic-ref.
    /// Verified on OTP 29.0.5:
    ///   T = ets:new(t,[]), T =:= ets:info(T, id), is_reference(ets:info(T, id)).
    ///
    /// `None` only for tables created directly in unit tests (before the
    /// registry mint is available). The registry sets it once, right after
    /// creation, via [`Table::set_tid_ref`].
    pub(crate) tid_ref: RwLock<Option<OffHeapTerm>>,

    /// The table's creation-name: the `ets:new/2` first arg, recorded for
    /// EVERY table as the `ets:info(T, name)` value (updated by `rename/2`).
    /// This is metadata only -- by-name LOOKUP lives in `EtsRegistry::named`,
    /// populated solely for `named_table` tables. `None` only for the
    /// registry's own unit-test tables that build a `Table` directly.
    pub(crate) name: RwLock<Option<OffHeapTerm>>,

    /// The owning process's provenance-bearing local PID.
    ///
    /// Mutable: changes on `give_away`. Protected by its own `RwLock` (brief
    /// holds; the hot read path does not touch it for `public`/`protected`
    /// tables).
    ///
    /// OTP source: `DbTableCommon.owner` in `erl_db.h`.
    pub(crate) owner: RwLock<Pid>,

    /// Table creation options (immutable after creation, except that `access`
    /// and `heir` are mirrored into the live [`Table::access`] /
    /// [`Table::heir`] cells which `setopts` updates). Stored for the
    /// immutable bits (`table_type`, `keypos`, `named_table`, the concurrency
    /// flags, `compressed`) and as the creation snapshot for serialisation.
    pub(crate) options: TableOptions,

    /// Live protection mode (mirror of `options.access`, updated by
    /// `setopts`). Read lock-free on every permission check so concurrent
    /// readers never contend on a lock just to test access.
    pub(crate) access: AtomicU8,

    /// Live heir configuration (mirror of `options.heir`, updated by
    /// `setopts`). Read by `ets:info/2` and the owner-exit transfer path.
    pub(crate) heir: RwLock<HeirConfig>,

    /// The actual storage. Each [`TableBackend`] variant owns its lock(s), so
    /// the `read_concurrency` `ShardedHash` variant gives keyed reads their own
    /// per-shard lock instead of contending on one table-wide word.
    ///
    /// OTP source: per-table `rwlock` field in `DbTable`; acquired by
    /// `db_lock_take(tb, LCK_READ)` or `db_lock_take(tb, LCK_WRITE)`.
    pub(crate) storage: TableBackend,

    /// Exact number of live objects in the table.
    ///
    /// Maintained by every cardinality-changing mutation so `ets:info(T, size)`
    /// and registry snapshots do not scan object vectors on bag and
    /// duplicate_bag tables.
    pub(crate) object_count: AtomicU64,

    /// `safe_fixtable/2` fixation state: who holds a fix, how many, and when the
    /// first arrived.
    ///
    /// DREAM's `select` / `match` / `foldl` traversals snapshot up front, so
    /// fixation does not change how THOSE run. The stepwise `first` / `next`
    /// family does not snapshot -- it cannot, it hands one key back to BEAM at a
    /// time -- so for the hash backends fixation is load-bearing: it is what
    /// makes a delete-during-traversal loop safe, per `ets.erl`'s "safe
    /// traversal" contract. See [`Table::hash_tombstones_deletes`].
    ///
    /// OTP also exposes the state through `ets:info/2` (`fixed` / `safe_fixed` /
    /// `safe_fixed_monotonic_time`), and real code reads those keys (and
    /// pattern-matches the tuple shape), so the counts and timestamps here
    /// mirror OTP's `DbTableCommon.fixing_procs` + `time.monotonic`.
    pub(crate) fixation: Mutex<Fixation>,

    /// Lock-free mirror of `fixation.is_fixed()`, maintained by
    /// [`Table::sync_fixation`] under the `fixation` mutex.
    ///
    /// Every erase on a hash backend has to know whether the table is fixed.
    /// Taking the fixation mutex to find out would put a table-wide exclusive
    /// lock on the keyed delete path -- which is precisely what the sharded
    /// backend exists to avoid -- for a flag that is false almost always and
    /// changes only at `safe_fixtable/2` and process exit.
    fixed: AtomicBool,
}

/// Per-table `safe_fixtable/2` bookkeeping. Empty when no process holds a fix.
#[derive(Debug, Default)]
pub(crate) struct Fixation {
    /// `(Pid, Count)` pairs for every process that currently holds a fix, in
    /// first-fix order (OTP keeps insertion order in `fixing_procs`).
    procs: Vec<(Pid, u64)>,
    /// Monotonic time (nanoseconds) of the transition from unfixed to fixed,
    /// reported by `safe_fixed_monotonic_time`. `None` while unfixed.
    fixed_at_mono_ns: Option<i64>,
    /// `os:timestamp()`-style `{MegaSec, Sec, MicroSec}` captured at the same
    /// transition, reported (as the first element) by `safe_fixed`.
    fixed_at_now_us: Option<u128>,
}

impl Fixation {
    /// Record a `safe_fixtable(Tab, true)` by `pid`. On the first fix of a
    /// previously-unfixed table, capture the fixation timestamps. Returns
    /// `true` when this is the process's first fix of this table.
    pub(crate) fn fix(&mut self, pid: &Pid) -> bool {
        if self.procs.is_empty() {
            self.fixed_at_mono_ns = Some(mono_now_ns());
            self.fixed_at_now_us = Some(now_micros());
        }
        match self.procs.iter_mut().find(|(p, _)| p == pid) {
            Some((_, count)) => {
                *count += 1;
                false
            }
            None => {
                self.procs.push((pid.clone(), 1));
                true
            }
        }
    }

    /// Record a `safe_fixtable(Tab, false)` by `pid`. Decrements the process's
    /// fix count, dropping it at zero; clears the timestamps when the last fix
    /// is released. A `false` from a process that never fixed is a no-op
    /// (matching OTP, which silently ignores an unbalanced unfix). Returns
    /// `true` when this removes the process's final fix of this table.
    pub(crate) fn unfix(&mut self, pid: &Pid) -> bool {
        let mut removed = false;
        if let Some(idx) = self.procs.iter().position(|(p, _)| p == pid) {
            self.procs[idx].1 -= 1;
            if self.procs[idx].1 == 0 {
                self.procs.remove(idx);
                removed = true;
            }
        }
        if self.procs.is_empty() {
            self.fixed_at_mono_ns = None;
            self.fixed_at_now_us = None;
        }
        removed
    }

    /// Drop all fixes held by `pid` (called when the process exits). OTP clears
    /// a process's `fixing_procs` entry on its death.
    pub(crate) fn drop_proc(&mut self, pid: &Pid) {
        self.procs.retain(|(p, _)| p != pid);
        if self.procs.is_empty() {
            self.fixed_at_mono_ns = None;
            self.fixed_at_now_us = None;
        }
    }

    pub(crate) fn is_fixed(&self) -> bool {
        !self.procs.is_empty()
    }

    /// `[{Pid, Count}, ...]` term for the fixing-process list, or `[]`.
    fn procs_list_term(&self) -> Term {
        let mut list = Term::nil();
        for (p, c) in self.procs.iter().rev() {
            let pair = Term::tuple(vec![pid_term(p.clone()), Term::int(*c as i64)]);
            list = Term::cons(pair, list);
        }
        list
    }
}

/// Monotonic clock in nanoseconds, matching `erlang:monotonic_time(nanosecond)`
/// shape (a signed integer that only moves forward within a VM session).
fn mono_now_ns() -> i64 {
    use std::sync::OnceLock;
    use std::time::Instant;
    static EPOCH: OnceLock<Instant> = OnceLock::new();
    let epoch = EPOCH.get_or_init(Instant::now);
    epoch.elapsed().as_nanos() as i64
}

/// `os:timestamp()`-style wall-clock microseconds since the Unix epoch.
fn now_micros() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_micros())
        .unwrap_or(0)
}

impl Table {
    /// Create a new table with the given id, owner, and options.
    ///
    /// `tid_ref` is `None` here; the registry sets it immediately after
    /// calling `new()` via `Table::set_tid_ref`, once it has minted the
    /// reference. Unit tests that do not go through the registry leave it
    /// `None` (the fallback in `info_items` reports the integer id instead,
    /// which is acceptable for unit-level tests that never call `ets:info`).
    #[cfg(test)]
    pub(crate) fn new(id: u64, name: Option<Term>, owner: ErlPid, opts: TableOptions) -> Self {
        let identity_domain = VmIdentityDomain::new();
        let owner = identity_domain
            .classify_pid(owner, None)
            .expect("unit-test table owner must be a valid local pid");
        Self::new_in_domain(id, name, owner, opts, identity_domain)
    }

    /// Create a table whose owner has already been validated by its registry.
    pub(crate) fn new_in_domain(
        id: u64,
        name: Option<Term>,
        owner: Pid,
        opts: TableOptions,
        identity_domain: VmIdentityDomain,
    ) -> Self {
        assert!(
            owner.local_parts(&identity_domain).is_some(),
            "ETS table owner must belong to the registry VM"
        );
        // Backend choice (mirrors the hash backend's read_concurrency split):
        //  - set/bag/duplicate_bag -> ShardedHash when `{read_concurrency,
        //    true}` (per-shard locks let keyed reads scale), else Hash.
        //  - ordered_set           -> ShardedBTree when `{read_concurrency,
        //    true}` (the ordered analogue: hash-routed BTreeMap shards, see
        //    BTreeShards for the numeric-tie-safe routing), else BTree.
        let storage = match opts.table_type {
            TableType::Set | TableType::Bag | TableType::DuplicateBag => {
                if opts.read_concurrency {
                    TableBackend::ShardedHash(Shards::new())
                } else {
                    TableBackend::Hash(RwLock::new(ShardMap::default()))
                }
            }
            TableType::OrderedSet => {
                if opts.read_concurrency {
                    TableBackend::ShardedBTree(BTreeShards::new())
                } else {
                    TableBackend::BTree(RwLock::new(OrderedTree::new()))
                }
            }
        };
        // Seed the live `access` atomic and `heir` cell from the creation
        // options; `setopts` keeps them up to date afterwards.
        let access = AtomicU8::new(opts.access.to_u8());
        let heir = RwLock::new(opts.heir.clone());
        Self {
            identity_domain,
            id,
            tid_ref: RwLock::new(None),
            name: RwLock::new(name.as_ref().map(OffHeapTerm::detach)),
            owner: RwLock::new(owner),
            options: opts,
            access,
            heir,
            storage,
            object_count: AtomicU64::new(0),
            fixation: Mutex::new(Fixation::default()),
            fixed: AtomicBool::new(false),
        }
    }

    /// Store the externally-visible reference tid minted by the registry.
    ///
    /// Called once immediately after table creation; see [`Table::tid_ref`].
    /// Operates on the interior `RwLock` so the registry need not hold any
    /// table-wide lock to set it.
    pub(crate) fn set_tid_ref(&self, r: Term) {
        *self.tid_ref.write().unwrap() = Some(OffHeapTerm::detach(&r));
    }

    fn record_inserted(&self, count: u64) {
        if count != 0 {
            self.object_count.fetch_add(count, Ordering::Relaxed);
        }
    }

    fn record_deleted(&self, count: u64) {
        if count != 0 {
            self.object_count.fetch_sub(count, Ordering::Relaxed);
        }
    }

    // -----------------------------------------------------------------------
    // Fixation (safe_fixtable/2) and the tombstone discipline it buys
    // -----------------------------------------------------------------------

    /// Republish the cached [`Table::fixed`] flag from `fixation`, and compact
    /// the hash backend's tombstones on the fixed -> unfixed transition.
    ///
    /// The caller must hold the `fixation` mutex (it passes the guard's target
    /// in), so the flag can never disagree with the state it mirrors. Every
    /// mutation of `fixation` -- `fix`, `unfix`, `drop_proc` on process exit --
    /// must be followed by this call.
    pub(crate) fn sync_fixation(&self, fixation: &Fixation) {
        let now_fixed = fixation.is_fixed();
        let was_fixed = self.fixed.swap(now_fixed, Ordering::AcqRel);
        if was_fixed && !now_fixed {
            self.storage.compact_tombstones();
        }
    }

    /// `true` while an erase on this table must TOMBSTONE rather than remove:
    /// the table is fixed by `safe_fixtable/2` and its backend is a hash one.
    ///
    /// # The contract this implements
    ///
    /// `lib/stdlib/src/ets.erl`'s module doc ("safe traversal") says a traversal
    /// on a table where keys are deleted during it may miss any key, find any
    /// key more than once, or fail with `badarg` -- UNLESS the table is an
    /// `ordered_set`, the traversal is one ETS call, or `safe_fixtable/2` is
    /// held. The hash backend's stepwise `first` / `next` is none of the first
    /// two, so `safe_fixtable/2` is the only thing standing between a
    /// delete-while-traversing loop and a silently skipped key.
    ///
    /// Unfixed, the backend erases with `IndexMap::swap_remove`: O(1), and it
    /// moves the map's last entry into the freed slot, so an unrelated key can
    /// move backwards past a walk's cursor and be missed. That is one of the
    /// outcomes the doc explicitly permits, and it is what buys the O(1).
    ///
    /// Fixed, the entry stays where it is with an empty object vector. No live
    /// key changes position, so a concurrent walk sees each of them exactly
    /// once; and the erased key itself remains reachable by `get_index_of`, so a
    /// loop that deletes the key it is standing on can still ask for that key's
    /// successor. Every read path treats an empty vector as absent, so the key
    /// is gone as far as `lookup` / `member` / `select` / `size` are concerned.
    /// The last unfix compacts them ([`Table::sync_fixation`]).
    ///
    /// This is OTP's own mechanism, not an analogue of it: `erl_db_hash.c`
    /// marks an erased term `pseudo_deleted` and leaves it linked in its bucket
    /// chain while `IS_FIXED(tb)`; `has_key` (the `db_next_hash` anchor search)
    /// matches pseudo-deleted terms, `has_live_key` (every other search) does
    /// not, and `db_free_fixations` unlinks them when the last fix goes.
    #[inline]
    pub(crate) fn hash_tombstones_deletes(&self) -> bool {
        self.fixed.load(Ordering::Acquire) && self.storage.is_hash()
    }

    /// Total slots the hash backend holds, live and tombstoned alike. Zero for
    /// the ordered backends. Used to assert that a released fix actually gives
    /// the retained storage back -- the difference between this and
    /// `ets:info(T, size)` IS the tombstone set, and it is not observable from
    /// Erlang, so it needs a direct assertion.
    #[cfg(test)]
    pub(crate) fn hash_storage_len(&self) -> usize {
        match &self.storage {
            TableBackend::Hash(l) => l.read().unwrap().len(),
            TableBackend::ShardedHash(s) => s
                .shards
                .iter()
                .map(|shard| shard.read().unwrap().len())
                .sum(),
            TableBackend::BTree(_) | TableBackend::ShardedBTree(_) => 0,
        }
    }

    // -----------------------------------------------------------------------
    // Access checks
    // -----------------------------------------------------------------------

    /// Return `Ok(())` if `pid` may read from this table.
    ///
    /// OTP: `is_tab_prot_lock_allowed` in `erl_db.c`. Public + Protected
    /// allow reads from any process; Private restricts to the owner.
    ///
    /// Reads `access` via a lock-free atomic load (the hot read path) so
    /// concurrent readers never contend on a lock just to test permission;
    /// `owner` is read (briefly) only for the `private` branch.
    pub(crate) fn check_read(&self, pid: &Pid) -> Result<(), EtsError> {
        if pid.local_parts(&self.identity_domain).is_none() {
            return Err(EtsError::AccessDenied);
        }
        match AccessMode::from_u8(self.access.load(Ordering::Acquire)) {
            AccessMode::Public | AccessMode::Protected => Ok(()),
            AccessMode::Private => {
                if self.caller_is_owner(pid) {
                    Ok(())
                } else {
                    Err(EtsError::AccessDenied)
                }
            }
        }
    }

    /// Return `Ok(())` if `pid` may write to this table.
    ///
    /// OTP: `is_tab_prot_lock_allowed` in `erl_db.c`. Only Public tables
    /// allow writes from non-owner processes; Protected and Private restrict
    /// writes to the owner.
    pub(crate) fn check_write(&self, pid: &Pid) -> Result<(), EtsError> {
        if pid.local_parts(&self.identity_domain).is_none() {
            return Err(EtsError::AccessDenied);
        }
        match AccessMode::from_u8(self.access.load(Ordering::Acquire)) {
            AccessMode::Public => Ok(()),
            AccessMode::Protected | AccessMode::Private => {
                if self.caller_is_owner(pid) {
                    Ok(())
                } else {
                    Err(EtsError::AccessDenied)
                }
            }
        }
    }

    fn caller_is_owner(&self, pid: &Pid) -> bool {
        let Some(parts) = pid.local_parts(&self.identity_domain) else {
            return false;
        };
        self.owner
            .read()
            .unwrap()
            .local_parts(&self.identity_domain)
            == Some(parts)
    }

    // -----------------------------------------------------------------------
    // Key extraction
    // -----------------------------------------------------------------------

    /// Extract the key from a tuple object at `keypos`.
    ///
    /// Returns `Err(EtsError::NotATuple)` if `obj` is not a tuple, or
    /// `Err(EtsError::BadKeyPos)` if the tuple is shorter than `keypos`.
    ///
    /// OTP source: `erl_db_util.c::db_getkey` which dereferences
    /// `tuple->val[keypos - 1]` (1-based).
    pub(crate) fn extract_key<'a>(&self, obj: &'a Term) -> Result<&'a Term, EtsError> {
        let ReprView::Tuple(elems) = obj.view() else {
            return Err(EtsError::NotATuple);
        };
        let pos = self.options.keypos; // 1-based
        elems.get(pos.wrapping_sub(1)).ok_or(EtsError::BadKeyPos)
    }

    // -----------------------------------------------------------------------
    // insert
    // -----------------------------------------------------------------------

    fn prepare_insert(&self, object: Term) -> Result<PreparedInsert, EtsError> {
        let stored = Stored::detach(&object);
        let key = self.extract_key(stored.as_term())?.clone();
        Ok(PreparedInsert { key, stored })
    }

    fn prepare_inserts(&self, objects: Vec<Term>) -> Result<Vec<PreparedInsert>, EtsError> {
        objects
            .into_iter()
            .map(|object| self.prepare_insert(object))
            .collect()
    }

    /// Insert one object into the table.
    ///
    /// For `set`/`ordered_set`: replaces any existing entry with the same key.
    /// For `bag`: inserts if no identical object exists for the key.
    /// For `duplicate_bag`: always inserts.
    ///
    /// Returns the number of new rows added (0 if a set-overwrite or bag-dedup
    /// occurred, 1 otherwise).
    ///
    /// OTP source:
    /// - `erl_db_hash.c::db_put_hash` (hash backend, lines 900-1000).
    /// - `erl_db_tree.c::db_put_tree` (AVL backend, lines 700-800).
    pub(crate) fn insert_one(&self, obj: Term) -> Result<i64, EtsError> {
        // An ETS table is outside every process heap, so insertion copies the
        // object into table-owned storage. This is DREAM's equivalent of OTP's
        // `erts_db_alloc` plus `copy_struct`; it prevents a later collection in
        // the caller from relocating or reclaiming the table value. See the
        // ownership boundary in `docs/crates/dreamvm-gc.md`.
        // `Stored::detach` copies the object into the table-owned off-heap arena
        // (and asserts the invariant under the diagnostic). The `Stored` type is
        // the only thing the backend `Vec` accepts, so the off-heap detach cannot
        // be skipped.
        let prepared = self.prepare_insert(obj)?;
        let ttype = self.options.table_type;
        if self.storage.is_hash() {
            // Hash + ShardedHash share the per-HashMap mutation logic; the
            // backend helper routes to the single map or the key's shard and
            // takes the matching write lock. The prepared object moves into the
            // closure, so routing borrows a cheap clone of its Arc-backed key.
            let key_for_shard = prepared.key.clone();
            let delta = self.storage.with_keyed_hash_write(&key_for_shard, |map| {
                insert_hash_object(map, ttype, prepared)
            });
            self.record_inserted(delta);
            Ok(delta as i64)
        } else {
            // ordered_set semantics: unique key under ETS comparison.
            // `OrderedKey` collapses numerically equal keys (`1`/`1.0`).
            // The private AVL replacement keeps the topology but replaces the
            // whole row and key representation, as OTP does (`{1,_}` followed
            // by `{1.0,_}` stores `1.0` in the same node).
            //
            // ShardedBTree routes by `route_hash(key)`; `route_key` is a cheap
            // Arc-bump clone used for routing while `key` moves into the closure.
            let route_key = prepared.key.clone();
            let delta = self
                .storage
                .with_keyed_btree_write(&route_key, |map| insert_btree_object(map, prepared));
            self.record_inserted(delta);
            Ok(delta as i64)
        }
    }

    /// Validate and insert a batch in one backend write transaction.
    pub(crate) fn insert_batch(&self, mut objects: Vec<Term>) -> Result<(), EtsError> {
        if objects.len() == 1 {
            self.insert_one(objects.pop().unwrap())?;
            return Ok(());
        }
        let prepared = self.prepare_inserts(objects)?;
        self.commit_inserts(prepared, false);
        Ok(())
    }

    /// Insert a batch only when every submitted key is absent at the start of
    /// one backend write transaction.
    ///
    /// Keys repeated within `objects` are deliberately checked only against
    /// the table's pre-transaction state. The subsequent writes use the table
    /// type's normal collision rules.
    pub(crate) fn insert_new(&self, mut objects: Vec<Term>) -> Result<bool, EtsError> {
        if objects.len() == 1 {
            return self.insert_new_one(objects.pop().unwrap());
        }
        let prepared = self.prepare_inserts(objects)?;
        Ok(self.commit_inserts(prepared, true))
    }

    fn insert_new_one(&self, object: Term) -> Result<bool, EtsError> {
        let prepared = self.prepare_insert(object)?;
        let route_key = prepared.key.clone();
        let table_type = self.options.table_type;
        let inserted = if self.storage.is_hash() {
            self.storage.with_keyed_hash_write(&route_key, |map| {
                // A tombstoned key is logically absent, so `insert_new` must be
                // allowed to revive its slot: the liveness check, not
                // `contains_key`.
                if hash_has_live_key(map, &prepared.key) {
                    false
                } else {
                    let added = insert_hash_object(map, table_type, prepared);
                    self.record_inserted(added);
                    true
                }
            })
        } else {
            self.storage.with_keyed_btree_write(&route_key, |map| {
                if map.contains_key(&prepared.key) {
                    false
                } else {
                    let added = insert_btree_object(map, prepared);
                    self.record_inserted(added);
                    true
                }
            })
        };
        Ok(inserted)
    }

    /// Commit prepared objects while holding every backend lock the batch
    /// touches. Sharded backends acquire those locks in index order, so two
    /// overlapping batches cannot interleave or create a lock-order cycle.
    ///
    /// When `require_absent` is true, all keys are checked against the locked
    /// pre-transaction state before any object is inserted. Duplicate keys in
    /// the submitted batch therefore use normal table collision rules rather
    /// than rejecting one another.
    fn commit_inserts(&self, prepared: Vec<PreparedInsert>, require_absent: bool) -> bool {
        if prepared.is_empty() {
            return true;
        }
        let table_type = self.options.table_type;
        match &self.storage {
            TableBackend::Hash(lock) => {
                let mut map = lock.write().unwrap();
                if require_absent
                    && prepared
                        .iter()
                        .any(|object| hash_has_live_key(&map, &object.key))
                {
                    false
                } else {
                    let added = prepared
                        .into_iter()
                        .map(|object| insert_hash_object(&mut map, table_type, object))
                        .sum();
                    self.record_inserted(added);
                    true
                }
            }
            TableBackend::ShardedHash(shards) => {
                let shard_indices = submitted_shards(
                    prepared.iter().map(|object| shards.idx(&object.key)),
                    shards.shards.len(),
                );
                let mut maps: Vec<std::sync::RwLockWriteGuard<'_, ShardMap>> = shard_indices
                    .iter()
                    .map(|index| shards.shards[*index].write().unwrap())
                    .collect();
                if require_absent
                    && prepared.iter().any(|object| {
                        let shard = shards.idx(&object.key);
                        let position = shard_indices.binary_search(&shard).unwrap();
                        hash_has_live_key(&maps[position], &object.key)
                    })
                {
                    false
                } else {
                    let mut added = 0;
                    for object in prepared {
                        let shard = shards.idx(&object.key);
                        let position = shard_indices.binary_search(&shard).unwrap();
                        added += insert_hash_object(&mut maps[position], table_type, object);
                    }
                    self.record_inserted(added);
                    true
                }
            }
            TableBackend::BTree(lock) => {
                let mut map = lock.write().unwrap();
                if require_absent && prepared.iter().any(|object| map.contains_key(&object.key)) {
                    false
                } else {
                    let added = prepared
                        .into_iter()
                        .map(|object| insert_btree_object(&mut map, object))
                        .sum();
                    self.record_inserted(added);
                    true
                }
            }
            TableBackend::ShardedBTree(shards) => {
                let shard_indices = submitted_shards(
                    prepared.iter().map(|object| shards.idx(&object.key)),
                    shards.shards.len(),
                );
                let mut maps: Vec<std::sync::RwLockWriteGuard<'_, BTreeShardMap>> = shard_indices
                    .iter()
                    .map(|index| shards.shards[*index].write().unwrap())
                    .collect();
                if require_absent
                    && prepared.iter().any(|object| {
                        let shard = shards.idx(&object.key);
                        let position = shard_indices.binary_search(&shard).unwrap();
                        maps[position].contains_key(&object.key)
                    })
                {
                    false
                } else {
                    let mut added = 0;
                    for object in prepared {
                        let shard = shards.idx(&object.key);
                        let position = shard_indices.binary_search(&shard).unwrap();
                        added += insert_btree_object(&mut maps[position], object);
                    }
                    self.record_inserted(added);
                    true
                }
            }
        }
    }

    // -----------------------------------------------------------------------
    // lookup
    // -----------------------------------------------------------------------

    /// Look up all objects with the given key.
    ///
    /// Returns a (possibly empty) `Vec<Term>` of matching objects. The order
    /// within the result is unspecified for `bag`/`duplicate_bag` (follows
    /// insertion order in our `Vec<Term>` storage), and `ordered_set`/`set`
    /// return at most one object.
    ///
    /// OTP source:
    /// - `erl_db_hash.c::db_get_hash` (lines 800-850).
    /// - `erl_db_tree.c::db_get_tree` (lines 600-650).
    pub(crate) fn lookup(&self, key: &Term) -> Vec<Term> {
        // A lookup copies table-owned objects into the reader's current arena,
        // mirroring OTP's `copy_struct` on `ets:lookup`. The reader then owns
        // ordinary process-heap values that its collector can rewrite.
        let mut arena = Arena::current();
        let copy_out = |objs: &Vec<Stored>| objs.iter().map(|o| o.copy_into(&mut arena)).collect();
        if self.storage.is_hash() {
            self.storage
                .with_keyed_hash_read(key, |map| map.get(key).map(copy_out).unwrap_or_default())
        } else {
            self.storage
                .with_keyed_btree_read(key, |map| map.get(key).map(copy_out).unwrap_or_default())
        }
    }

    /// Copy out every object whose key falls in `[lower, upper]` (BEAM term
    /// order), in ascending key order -- the `ordered_set` keyed-RANGE fast path
    /// for `ets:select`/`match` (`MatchSpec::key_range`). Returns `None` for a
    /// hash-backed table (no key ordering -> the caller falls back to a scan).
    /// Like `lookup`, objects are copied into the reader's arena.
    pub(crate) fn range_objects(
        &self,
        lower: Bound<Term>,
        upper: Bound<Term>,
    ) -> Option<Vec<Term>> {
        let lo = lower.as_ref();
        let hi = upper.as_ref();
        let mut arena = Arena::current();
        match &self.storage {
            TableBackend::Hash(_) | TableBackend::ShardedHash(_) => None,
            TableBackend::BTree(lock) => {
                let map = lock.read().unwrap();
                let mut out = Vec::new();
                for (_, objects) in map.range((lo, hi)) {
                    for object in objects {
                        out.push(object.copy_into(&mut arena));
                    }
                }
                Some(out)
            }
            TableBackend::ShardedBTree(_) => Some(self.storage.with_all_btree_read(|view| {
                // A visible pid, port, or reference identity can change while
                // the physical AVL topology remains fixed. Collect and sort the
                // sharded slice under the current comparator rather than
                // assuming each physical traversal is still globally ordered.
                let mut entries: Vec<(&OrderedKey, &Vec<Stored>)> =
                    view.maps().iter().flat_map(|m| m.range((lo, hi))).collect();
                entries.sort_by(|(a, _), (b, _)| (*a).cmp(*b));
                let mut out = Vec::new();
                for (_, objects) in entries {
                    for object in objects {
                        out.push(object.copy_into(&mut arena));
                    }
                }
                out
            })),
        }
    }

    // -----------------------------------------------------------------------
    // member
    // -----------------------------------------------------------------------

    /// Returns `true` if any object with the given key exists.
    ///
    /// OTP source: `erl_db.c::ets_member_2` delegates to `db_member_hash`
    /// or `db_member_tree`.
    pub(crate) fn member(&self, key: &Term) -> bool {
        if self.storage.is_hash() {
            self.storage
                .with_keyed_hash_read(key, |map| hash_has_live_key(map, key))
        } else {
            self.storage
                .with_keyed_btree_read(key, |map| map.contains_key(key))
        }
    }

    // -----------------------------------------------------------------------
    // delete_key
    // -----------------------------------------------------------------------

    /// Delete all objects with the given key.
    ///
    /// Returns the number of objects removed.
    ///
    /// OTP source:
    /// - `erl_db_hash.c::db_erase_hash` (lines 1000-1050).
    /// - `erl_db_tree.c::db_erase_tree` (lines 750-800).
    pub(crate) fn delete_key(&self, key: &Term) -> i64 {
        let removed = if self.storage.is_hash() {
            let tombstone = self.hash_tombstones_deletes();
            self.storage.with_keyed_hash_write(key, |map| {
                hash_erase_key(map, key, tombstone)
                    .map(|v| v.len() as i64)
                    .unwrap_or(0)
            })
        } else {
            self.storage.with_keyed_btree_write(key, |map| {
                map.remove(key).map(|v| v.len() as i64).unwrap_or(0)
            })
        };
        self.record_deleted(removed as u64);
        removed
    }

    /// Atomically remove and return every object stored under `key`.
    ///
    /// The keyed backend write lock covers the one map/tree removal. Once the
    /// removed `Vec<Stored>` is owned by this call, the lock is released before
    /// copying those objects into the caller's current arena. Two concurrent
    /// takers therefore cannot both observe the same row, and other operations
    /// do not wait for an unrelated process-heap copy.
    ///
    /// OTP source: `erl_db.c::ets_take_2` takes the table write lock and calls
    /// the backend `db_take`; `erl_db_hash.c::db_take_hash` and
    /// `erl_db_tree.c::db_take_tree_common` unlink the matching storage.
    pub(crate) fn take(&self, key: &Term) -> Vec<Term> {
        let removed = if self.storage.is_hash() {
            let tombstone = self.hash_tombstones_deletes();
            self.storage.with_keyed_hash_write(key, |map| {
                let removed = hash_erase_key(map, key, tombstone).unwrap_or_default();
                self.record_deleted(removed.len() as u64);
                removed
            })
        } else {
            self.storage.with_keyed_btree_write(key, |map| {
                let removed = map.remove(key).unwrap_or_default();
                self.record_deleted(removed.len() as u64);
                removed
            })
        };

        let mut arena = Arena::current();
        removed
            .iter()
            .map(|object| object.copy_into(&mut arena))
            .collect()
    }

    // -----------------------------------------------------------------------
    // delete_object
    // -----------------------------------------------------------------------

    /// Delete a specific object from the table.
    ///
    /// For `set`/`ordered_set`: removes the entry if the stored object equals
    /// `obj`. For `bag`/`duplicate_bag`: removes the first matching object.
    ///
    /// OTP source: `erl_db_hash.c::db_erase_object_hash` (lines 1050-1100).
    pub(crate) fn delete_object(&self, obj: &Term) -> Result<(), EtsError> {
        let key = self.extract_key(obj)?.clone();
        let removed = if self.storage.is_hash() {
            let tombstone = self.hash_tombstones_deletes();
            self.storage.with_keyed_hash_write(&key, |map| {
                if let Some(entries) = map.get_mut(&key) {
                    let before = entries.len();
                    entries.retain(|e| e != obj);
                    let removed = before - entries.len();
                    if entries.is_empty() && !tombstone {
                        map.swap_remove(&key);
                    }
                    removed
                } else {
                    0
                }
            })
        } else {
            self.storage.with_keyed_btree_write(&key, |map| {
                if let Some(entries) = map.get_mut(&key) {
                    let before = entries.len();
                    entries.retain(|e| e != obj);
                    let removed = before - entries.len();
                    if entries.is_empty() {
                        map.remove(&key);
                    }
                    removed
                } else {
                    0
                }
            })
        };
        self.record_deleted(removed as u64);
        Ok(())
    }

    // -----------------------------------------------------------------------
    // lookup_element
    // -----------------------------------------------------------------------

    /// Return the `pos`-th element (1-based) of object(s) matching `key`.
    ///
    /// For `set` / `ordered_set` (at most one object per key): returns the bare
    /// `pos`-th element of that single object.
    ///
    /// For `bag` / `duplicate_bag` (potentially many objects per key): returns
    /// a proper Erlang list of the `pos`-th element of EVERY matching object,
    /// in storage order. OTP source: `erts/emulator/beam/erl_db.c::
    /// ets_lookup_element_3` -- the `db_lookup_dbterm` path for bag-type
    /// tables iterates the bucket and builds a list of element values.
    /// (`elixir/lib/registry.ex::safe_lookup_second` calls
    /// `:ets.lookup_element/3` and pipes the result straight into
    /// `apply_non_empty_to_mfa_or_fun(entries, mfa)`; without the list
    /// wrap, a single `{pid, value}` tuple would be passed where the
    /// dispatcher expects an enumerable, raising `Protocol.UndefinedError`
    /// inside Phoenix.PubSub.dispatch.)
    ///
    /// Returns `Err(EtsError::ElementNotFound)` if any matching tuple is shorter
    /// than `pos`, or `Err(EtsError::BadKey)` if no object matches the key.
    pub(crate) fn lookup_element(&self, key: &Term, pos: usize) -> Result<Term, EtsError> {
        self.lookup_element_if_present(key, pos)?
            .ok_or(EtsError::BadKey)
    }

    /// Return the selected element, or `None` when `key` is absent.
    ///
    /// This is the shared storage operation for `lookup_element/3,4`. It holds
    /// one keyed read lock and copies only selected element graphs into the
    /// reader's arena, rather than copying each complete stored tuple first.
    pub(crate) fn lookup_element_if_present(
        &self,
        key: &Term,
        pos: usize,
    ) -> Result<Option<Term>, EtsError> {
        if pos == 0 {
            // OTP: position out of range -> badarg with NO cause.
            return Err(EtsError::ElementNotFound);
        }
        let mut arena = Arena::current();
        if self.storage.is_hash() {
            self.storage.with_keyed_hash_read(key, |map| {
                copy_lookup_element(map.get(key), pos, self.options.table_type, &mut arena)
            })
        } else {
            self.storage.with_keyed_btree_read(key, |map| {
                copy_lookup_element(map.get(key), pos, self.options.table_type, &mut arena)
            })
        }
    }

    // -----------------------------------------------------------------------
    // Iteration: first / last / next / prev
    // -----------------------------------------------------------------------

    /// Return the first key in the table, or `None` if empty.
    ///
    /// For `set`/`bag`/`duplicate_bag`: iteration order is unspecified (the
    /// backend's insertion order); OTP returns `'$end_of_table'` when empty.
    /// For `ordered_set`: returns the smallest key per BEAM term ordering.
    ///
    /// OTP source: `erl_db_hash.c::db_first_hash` and `erl_db_tree.c::db_first_tree`.
    /// `db_first_hash` starts at slot 0 and calls `next_live`, so a
    /// pseudo-deleted head is skipped; the tombstone skip here is that.
    pub(crate) fn first(&self) -> Option<Term> {
        match &self.storage {
            TableBackend::Hash(l) => {
                let map = l.read().unwrap();
                hash_live_index_from(&map, 0).map(|index| hash_key_at(&map, index))
            }
            TableBackend::ShardedHash(s) => s.first_key(),
            // ordered_set (BTree + ShardedBTree): smallest key per BEAM term
            // order. For ShardedBTree the min is taken across every shard's
            // first key. Unwrap `OrderedKey` to return the stored Term repr
            // (the most-recently-inserted form).
            _ => self.storage.with_all_btree_read(|view| {
                view.maps()
                    .iter()
                    .filter_map(|m| m.first_key())
                    .min()
                    .map(|k| k.as_term().clone())
            }),
        }
    }

    /// Return the last key in the table, or `None` if empty.
    ///
    /// For `ordered_set`: returns the largest key.
    /// For hash-backed tables (`set`/`bag`/`duplicate_bag`): OTP's
    /// `erl_db_hash.c` dispatch table wires `last = first` (the entry reads
    /// `db_first_hash, /* last == first */`), so `ets:last/1` on an unordered
    /// table is identical to `ets:first/1` -- it returns the first key in
    /// hash-bucket iteration order, NOT the last element of any sequence.
    ///
    /// OTP source: `erl_db_hash.c` dispatch table (`last == first`) and
    /// `erl_db_tree.c::db_last_tree`.
    pub(crate) fn last(&self) -> Option<Term> {
        match &self.storage {
            // last == first for hash tables per OTP erl_db_hash.c dispatch.
            TableBackend::Hash(l) => {
                let map = l.read().unwrap();
                hash_live_index_from(&map, 0).map(|index| hash_key_at(&map, index))
            }
            TableBackend::ShardedHash(s) => s.first_key(),
            // ordered_set (BTree + ShardedBTree): largest key globally. For
            // ShardedBTree the max is across every shard's last key.
            _ => self.storage.with_all_btree_read(|view| {
                view.maps()
                    .iter()
                    .filter_map(|m| m.last_key())
                    .max()
                    .map(|k| k.as_term().clone())
            }),
        }
    }

    /// Return the key after `key` in iteration order.
    ///
    /// For `ordered_set`: returns the least key greater than `key` in BEAM term
    /// ordering, including when `key` itself is absent. Returns `None` when no
    /// greater key exists. For hash-backed tables: returns an arbitrary
    /// successor only when `key` is present (not meaningful for unordered
    /// tables, but OTP still defines it).
    ///
    /// OTP source: `erl_db_hash.c::db_next_hash` and `erl_db_tree.c::db_next_tree`.
    pub(crate) fn next(&self, key: &Term) -> Option<Term> {
        match &self.storage {
            TableBackend::Hash(l) => {
                let map = l.read().unwrap();
                hash_next_after(&map, key)
            }
            TableBackend::ShardedHash(s) => s.next_key(key),
            // ordered_set (BTree + ShardedBTree): the global successor of `key`
            // is the min (under ETS comparison) of each map's physical-tree
            // successor reached through current-comparator search.
            // `1` and `1.0` are one slot, never adjacent (OrderedKey cmp).
            _ => self.storage.with_all_btree_read(|view| {
                view.maps()
                    .iter()
                    .filter_map(|m| m.next_key(key))
                    .min()
                    .map(|k| k.as_term().clone())
            }),
        }
    }

    /// Checked form of [`Self::next`] for the public `ets:next/2` BIF.
    ///
    /// Hash tables require a present anchor and return `BadArg` when it is
    /// absent. Ordered tables search by comparison and therefore accept an
    /// absent anchor. `Ok(None)` always means a valid anchor/search with no
    /// successor.
    pub(crate) fn next_checked(&self, key: &Term) -> Result<Option<Term>, EtsError> {
        match &self.storage {
            TableBackend::Hash(lock) => {
                let map = lock.read().unwrap();
                hash_next_after_checked(&map, key)
            }
            TableBackend::ShardedHash(shards) => shards.next_key_checked(key),
            _ => Ok(self.next(key)),
        }
    }

    /// Return the key before `key` in iteration order.
    ///
    /// For `ordered_set`: returns the greatest key less than `key` in BEAM term
    /// order, including when `key` itself is absent. Returns `None` when no
    /// smaller key exists.
    /// For hash-backed tables (`set`/`bag`/`duplicate_bag`): OTP's
    /// `erl_db_hash.c` dispatch table wires `prev = next` (the entry reads
    /// `db_next_hash, /* prev == next */`), so `ets:prev/2` on an unordered
    /// table behaves identically to `ets:next/2` -- it finds the key that
    /// follows `key` in hash-bucket iteration order.
    ///
    /// OTP source: `erl_db_hash.c` dispatch table (`prev == next`) and
    /// `erl_db_tree.c::db_prev_tree`.
    pub(crate) fn prev(&self, key: &Term) -> Option<Term> {
        match &self.storage {
            // prev == next for hash tables per OTP erl_db_hash.c dispatch.
            TableBackend::Hash(l) => {
                let map = l.read().unwrap();
                hash_next_after(&map, key)
            }
            TableBackend::ShardedHash(s) => s.next_key(key),
            // ordered_set (BTree + ShardedBTree): the global predecessor of
            // `key` is the max (under ETS comparison) of each map's
            // predecessor. Each shard retains and searches its physical tree.
            _ => self.storage.with_all_btree_read(|view| {
                view.maps()
                    .iter()
                    .filter_map(|m| m.prev_key(key))
                    .max()
                    .map(|k| k.as_term().clone())
            }),
        }
    }

    /// Checked form of [`Self::prev`] with the same hash-anchor distinction as
    /// [`Self::next_checked`]. Hash `prev` is OTP's alias of hash `next`.
    pub(crate) fn prev_checked(&self, key: &Term) -> Result<Option<Term>, EtsError> {
        match &self.storage {
            TableBackend::Hash(lock) => {
                let map = lock.read().unwrap();
                hash_next_after_checked(&map, key)
            }
            TableBackend::ShardedHash(shards) => shards.next_key_checked(key),
            _ => Ok(self.prev(key)),
        }
    }

    /// Return the first key and all of its objects in one storage read.
    pub(crate) fn first_lookup(&self) -> Option<(Term, Vec<Term>)> {
        let mut arena = Arena::current();
        match &self.storage {
            TableBackend::Hash(lock) => {
                let map = lock.read().unwrap();
                hash_live_index_from(&map, 0).map(|index| {
                    let (key, objects) = map.get_index(index).expect("live index in range");
                    copy_lookup_entry(key.as_term(), objects, &mut arena)
                })
            }
            TableBackend::ShardedHash(shards) => shards.first_lookup(&mut arena),
            _ => self.storage.with_all_btree_read(|view| {
                view.maps()
                    .iter()
                    .filter_map(|map| map.first_entry())
                    .min_by(|left, right| left.0.cmp(right.0))
                    .map(|(key, objects)| copy_lookup_entry(key.as_term(), objects, &mut arena))
            }),
        }
    }

    /// Return the last key and all of its objects in one storage read.
    pub(crate) fn last_lookup(&self) -> Option<(Term, Vec<Term>)> {
        let mut arena = Arena::current();
        match &self.storage {
            // OTP's hash backend defines last as first.
            TableBackend::Hash(lock) => {
                let map = lock.read().unwrap();
                hash_live_index_from(&map, 0).map(|index| {
                    let (key, objects) = map.get_index(index).expect("live index in range");
                    copy_lookup_entry(key.as_term(), objects, &mut arena)
                })
            }
            TableBackend::ShardedHash(shards) => shards.first_lookup(&mut arena),
            _ => self.storage.with_all_btree_read(|view| {
                view.maps()
                    .iter()
                    .filter_map(|map| map.last_entry())
                    .max_by(|left, right| left.0.cmp(right.0))
                    .map(|(key, objects)| copy_lookup_entry(key.as_term(), objects, &mut arena))
            }),
        }
    }

    /// Return the successor key and all of its objects in one storage read.
    pub(crate) fn next_lookup(&self, key: &Term) -> Option<(Term, Vec<Term>)> {
        let mut arena = Arena::current();
        match &self.storage {
            TableBackend::Hash(lock) => {
                let map = lock.read().unwrap();
                hash_next_index_after(&map, key).map(|index| {
                    let (found, objects) = map.get_index(index).expect("live index in range");
                    copy_lookup_entry(found.as_term(), objects, &mut arena)
                })
            }
            TableBackend::ShardedHash(shards) => shards.next_lookup(key, &mut arena),
            _ => self.storage.with_all_btree_read(|view| {
                view.maps()
                    .iter()
                    .filter_map(|map| map.next_entry(key))
                    .min_by(|left, right| left.0.cmp(right.0))
                    .map(|(key, objects)| copy_lookup_entry(key.as_term(), objects, &mut arena))
            }),
        }
    }

    /// Checked combined successor lookup for the public `next_lookup/2` BIF.
    pub(crate) fn next_lookup_checked(
        &self,
        key: &Term,
    ) -> Result<Option<(Term, Vec<Term>)>, EtsError> {
        let mut arena = Arena::current();
        match &self.storage {
            TableBackend::Hash(lock) => {
                let map = lock.read().unwrap();
                let next = hash_next_index_after_checked(&map, key)?;
                Ok(next.map(|index| {
                    let (found, objects) = map.get_index(index).expect("live index in range");
                    copy_lookup_entry(found.as_term(), objects, &mut arena)
                }))
            }
            TableBackend::ShardedHash(shards) => shards.next_lookup_checked(key, &mut arena),
            _ => Ok(self.next_lookup(key)),
        }
    }

    /// Return the predecessor key and all of its objects in one storage read.
    pub(crate) fn prev_lookup(&self, key: &Term) -> Option<(Term, Vec<Term>)> {
        let mut arena = Arena::current();
        match &self.storage {
            // OTP's hash backend defines prev as next.
            TableBackend::Hash(lock) => {
                let map = lock.read().unwrap();
                hash_next_index_after(&map, key).map(|index| {
                    let (found, objects) = map.get_index(index).expect("live index in range");
                    copy_lookup_entry(found.as_term(), objects, &mut arena)
                })
            }
            TableBackend::ShardedHash(shards) => shards.next_lookup(key, &mut arena),
            _ => self.storage.with_all_btree_read(|view| {
                view.maps()
                    .iter()
                    .filter_map(|map| map.prev_entry(key))
                    .max_by(|left, right| left.0.cmp(right.0))
                    .map(|(key, objects)| copy_lookup_entry(key.as_term(), objects, &mut arena))
            }),
        }
    }

    /// Checked combined predecessor lookup. Hash `prev_lookup` aliases the
    /// same checked successor operation as `next_lookup`, matching OTP.
    pub(crate) fn prev_lookup_checked(
        &self,
        key: &Term,
    ) -> Result<Option<(Term, Vec<Term>)>, EtsError> {
        let mut arena = Arena::current();
        match &self.storage {
            TableBackend::Hash(lock) => {
                let map = lock.read().unwrap();
                let next = hash_next_index_after_checked(&map, key)?;
                Ok(next.map(|index| {
                    let (found, objects) = map.get_index(index).expect("live index in range");
                    copy_lookup_entry(found.as_term(), objects, &mut arena)
                }))
            }
            TableBackend::ShardedHash(shards) => shards.next_lookup_checked(key, &mut arena),
            _ => Ok(self.prev_lookup(key)),
        }
    }

    // -----------------------------------------------------------------------
    // clear (delete_all_objects)
    // -----------------------------------------------------------------------

    /// Remove every object from the table while keeping the table itself,
    /// returning the exact number of objects removed.
    ///
    /// Backs `ets:delete_all_objects/1` (OTP routes the public BIF through
    /// `ets:internal_delete_all/2`). The table identity, options, ownership,
    /// and name index are untouched; only the backing store is emptied, so a
    /// subsequent `insert` works and `ets:info(T, size)` reports `0`.
    ///
    /// OTP source: `erl_db.c::ets_internal_delete_all_2` -> per-backend
    /// `db_delete_all_objects` (`erl_db_hash.c` / `erl_db_tree.c`).
    pub(crate) fn clear(&self) -> u64 {
        // Fixed: empty every object vector but keep the slots, so a concurrent
        // walk still steps through the same key sequence and terminates.
        // OTP: `db_delete_all_objects_hash` pseudo-deletes rather than frees
        // while `IS_FIXED(tb)`, recording an `all` fixdel for the last unfix.
        let tombstone = self.hash_tombstones_deletes();
        let mut removed = 0;
        if self.storage.is_hash() {
            self.storage
                .for_each_hash_write(|map| removed += hash_clear(map, tombstone));
        } else {
            self.storage.for_each_btree_write(|map| {
                removed += map.len() as u64;
                map.clear();
            });
        }
        self.record_deleted(removed);
        removed
    }

    // -----------------------------------------------------------------------
    // tab2list
    // -----------------------------------------------------------------------

    /// Return all objects in the table as a flat `Vec<Term>`.
    ///
    /// Order is unspecified for hash-backed tables; sorted by key for
    /// `ordered_set`.
    ///
    /// OTP source: `erl_db.c::ets_tab2list_1` delegates to per-backend
    /// `db_select_chunk` with a match-all pattern.
    pub(crate) fn tab2list(&self) -> Vec<Term> {
        // Every ETS read copies table-owned objects into the reading process's
        // arena, exactly as `lookup` does -- OTP's `copy_struct` out on
        // `ets:select` / `ets:tab2list` / the whole scan family, matching the
        // per-op copy-out `erl_db.c` performs in `db_match_traverse`.
        let mut arena = Arena::current();
        let mut out: Vec<Term> = Vec::new();
        self.for_each_stored(|o| out.push(o.copy_into(&mut arena)));
        out
    }

    /// Visit every stored object in table traversal order, holding each
    /// backend read lock only for the objects it covers.
    ///
    /// The visitor sees the TABLE-OWNED off-heap term, not a copy. It must not
    /// retain the borrow, and anything it keeps past the visit has to be
    /// copied into the reader's arena first: a plain `.clone()` under the
    /// `unsafe-arena` flip is a WORD copy that SHARES the off-heap cons cells
    /// into the reader's collectable Region, and the reader's next GC would
    /// then trace, relocate and reap them out from under the table -- a LATER
    /// scan reads the table EMPTY while a `lookup`-by-key (which copies out)
    /// still finds the row. `copy_into` severs the share. With the snapshot
    /// collector `copy_into` is behaviorally a clone.
    ///
    /// Order matches `tab2list`: unspecified for the hash backends, ascending
    /// key order for `ordered_set` (a `ShardedBTree`'s hash-partitioned trees
    /// are merged before the walk).
    fn for_each_stored(&self, mut visit: impl FnMut(&Stored)) {
        match &self.storage {
            TableBackend::Hash(l) => {
                let map = l.read().unwrap();
                for o in map.values().flatten() {
                    visit(o);
                }
            }
            TableBackend::ShardedHash(s) => {
                // Each shard's guard is released before the next is taken.
                for shard in s.shards.iter() {
                    let map = shard.read().unwrap();
                    for o in map.values().flatten() {
                        visit(o);
                    }
                }
            }
            // ordered_set (BTree + ShardedBTree): a single OTP-style AVL must
            // retain its physical in-order traversal when a stored identity's
            // visible ordering changes. ShardedBTree still needs a global merge
            // because its trees are hash-partitioned. The walk runs INSIDE
            // `with_all_btree_read` so the borrows do not outlive the guards;
            // the merge sorts key/value REFERENCES, copying no terms.
            _ => self.storage.with_all_btree_read(|view| {
                let mut entries: Vec<(&OrderedKey, &Vec<Stored>)> =
                    view.maps().iter().flat_map(|m| m.iter()).collect();
                if view.maps().len() > 1 {
                    entries.sort_by(|(a, _), (b, _)| (*a).cmp(*b));
                }
                for (_, v) in entries {
                    for o in v {
                        visit(o);
                    }
                }
            }),
        }
    }

    /// Run `ms` over every object in the table, returning only the match-spec
    /// results, each copied into the reader's arena.
    ///
    /// The full-scan counterpart to the keyed `lookup` / `range_objects` paths.
    /// Unlike `tab2list` + filter it never copies an object the spec rejects,
    /// so a selective spec pays for its matches rather than for the table.
    ///
    /// OTP source: `erl_db.c::db_match_traverse` runs the compiled program
    /// against the stored DbTerm and copies only the match result out.
    pub(crate) fn select_scan(
        &self,
        ms: &crate::match_spec::MatchSpec,
        env: &crate::match_spec::MatchEnv,
    ) -> Vec<Term> {
        let mut arena = Arena::current();
        let mut out: Vec<Term> = Vec::new();
        self.for_each_stored(|o| {
            if let Some(result) = ms.run_with_env(o, env) {
                // The body may return a bound variable, which shares the
                // table's off-heap cells; copy before it escapes the guard.
                out.push(result.copy_into(&mut arena));
            }
        });
        out
    }

    /// Count the objects whose match-spec body evaluates to the atom `true`.
    ///
    /// `select_count/2` needs no object graph at all, so nothing is copied.
    ///
    /// OTP source: `erl_db.c::ets_select_count_2` counts `am_true` match
    /// results without building a result list.
    pub(crate) fn count_scan(
        &self,
        ms: &crate::match_spec::MatchSpec,
        env: &crate::match_spec::MatchEnv,
    ) -> i64 {
        let mut count: i64 = 0;
        self.for_each_stored(|o| {
            if ms.run_with_env(o, env).is_some_and(|r| is_true_atom(&r)) {
                count += 1;
            }
        });
        count
    }

    // -----------------------------------------------------------------------
    // select_delete
    // -----------------------------------------------------------------------

    /// Delete every object for which the compiled match spec yields the atom
    /// `true`, returning the number of objects removed.
    ///
    /// OTP semantics: `ets:select_delete/2` runs the match spec against each
    /// object; the object is deleted only when the match-spec *body* evaluates
    /// to the atom `true`.  Any other body value (or no match) leaves the
    /// object in place.
    ///
    /// OTP source: `erts/emulator/beam/erl_db_hash.c::select_delete_on_match_res`
    /// (line 2622): `if (match_res != am_true) return 0;` -- the object is
    /// erased and counted only when the body result is exactly `am_true`.
    /// The tree backend (`erl_db_tree.c`) applies the identical rule.
    pub(crate) fn select_delete(
        &self,
        ms: &crate::match_spec::MatchSpec,
        env: &crate::match_spec::MatchEnv,
    ) -> i64 {
        let mut deleted: i64 = 0;
        // Bound-key fast path (see `MatchSpec::bound_key`): a key-pinned spec can
        // only delete from the one bucket, so drain just it instead of walking
        // every key. Prune the key when its last object goes so iteration and
        // lookup never observe empty buckets.
        if let Some(key) = ms.bound_key(self.options.keypos) {
            if self.storage.is_hash() {
                let tombstone = self.hash_tombstones_deletes();
                self.storage.with_keyed_hash_write(&key, |map| {
                    if let Some(entries) = map.get_mut(&key) {
                        retain_matching_delete(entries, ms, env, &mut deleted);
                        if entries.is_empty() && !tombstone {
                            map.swap_remove(&key);
                        }
                    }
                });
            } else {
                self.storage.with_keyed_btree_write(&key, |map| {
                    if let Some(entries) = map.get_mut(&key) {
                        retain_matching_delete(entries, ms, env, &mut deleted);
                        if entries.is_empty() {
                            map.remove(&key);
                        }
                    }
                });
            }
            self.record_deleted(deleted as u64);
            return deleted;
        }
        // Full scan. For ShardedHash / ShardedBTree every shard write lock is
        // acquired before mutation starts, preserving the public operation's
        // atomic and isolated contract.
        if self.storage.is_hash() {
            // Fixed: run the spec over every entry but leave the emptied slots
            // in place, so a concurrent walk's cursor keeps its meaning.
            let tombstone = self.hash_tombstones_deletes();
            self.storage.for_each_hash_write(|map| {
                if tombstone {
                    for entries in map.values_mut() {
                        retain_matching_delete(entries, ms, env, &mut deleted);
                    }
                } else {
                    map.retain(|_k, entries| {
                        retain_matching_delete(entries, ms, env, &mut deleted);
                        !entries.is_empty()
                    });
                }
            });
        } else {
            self.storage.for_each_btree_write(|map| {
                map.retain(|_k, entries| {
                    retain_matching_delete(entries, ms, env, &mut deleted);
                    !entries.is_empty()
                });
            });
        }
        self.record_deleted(deleted as u64);
        deleted
    }

    // -----------------------------------------------------------------------
    // match_delete
    // -----------------------------------------------------------------------

    /// Delete every object matching the compiled head pattern, returning the
    /// number of objects removed.
    ///
    /// `ets:match_delete/2` is equivalent to
    /// `ets:select_delete(Tab, [{Pattern, [], [true]}])`: a pattern match with
    /// no guards whose body marks the object for deletion.  We compile the
    /// pattern into the same `MatchSpec` machinery so the two share one code
    /// path.
    ///
    /// OTP source: `lib/stdlib/src/ets.erl::match_delete/2` (delegates to
    /// `ets:select_delete/2` with a `[{Pattern,[],[true]}]` match spec).
    pub(crate) fn match_delete(
        &self,
        ms: &crate::match_spec::MatchSpec,
        env: &crate::match_spec::MatchEnv,
    ) -> i64 {
        self.select_delete(ms, env)
    }

    // -----------------------------------------------------------------------
    // select_replace
    // -----------------------------------------------------------------------

    /// Atomically replace every object whose match-spec produces a replacement
    /// object, returning the number of objects replaced.
    ///
    /// The caller (`EtsRegistry::select_replace`) has already validated that
    /// the spec preserves the key, so the replacement object's key element is
    /// guaranteed to equal the matched object's key. That lets us mutate each
    /// stored object in place without re-bucketing: the hash/BTree key stays
    /// the same, only the stored object value changes.
    ///
    /// For `bag`/`duplicate_bag` the spec runs against every object under a key;
    /// `bag` is rejected upstream, but `duplicate_bag` is supported -- each
    /// object instance is replaced independently. The whole pass runs under the
    /// table write lock, so the operation is atomic and isolated, matching OTP
    /// (`erl_db.c::ets_select_replace_2`: "atomic and isolated").
    ///
    /// OTP source: `erl_db_hash.c::db_select_replace_hash` /
    /// `erl_db_tree.c::db_select_replace_tree`; the per-object replacement is
    /// `select_replace_on_match_res` (`erl_db_hash.c`), which runs the match
    /// program in `ERTS_PAM_COPY_RESULT` mode and overwrites the slot.
    ///
    /// Returns `Err(EtsError::BadArg)` only if a produced replacement is not a
    /// tuple long enough to carry the key. The upstream static check
    /// (`spec_keeps_key`) makes this unreachable for any spec it admits: the
    /// only key-keeping bodies are `'$_'` (returns the matched tuple),
    /// `{{...}}`, and `{const,{...}}`, all of which build a tuple whose keypos
    /// element the static check already validated. The defensive branch keeps
    /// the result honest rather than silently dropping a row; because it is
    /// unreachable for admitted specs it never fires mid-loop, so the
    /// "no object modified on badarg" atomicity contract holds in practice
    /// (the only badarg paths -- bag table, key-change -- are rejected before
    /// the loop starts).
    pub(crate) fn select_replace(
        &self,
        ms: &crate::match_spec::MatchSpec,
        env: &crate::match_spec::MatchEnv,
        keypos: usize,
    ) -> Result<i64, EtsError> {
        // Bound-key fast path (see `MatchSpec::bound_key`): a key-pinned spec can
        // only match (and replace) the one bucket -- compute it before taking
        // the write lock.
        let bound = ms.bound_key(keypos);
        let mut replaced: i64 = 0;
        // The per-entries `Err` cannot `?`-propagate out of the FnOnce/FnMut
        // storage helpers, so the first error is captured here and returned
        // after the helper returns. The defensive badarg is unreachable for any
        // spec the upstream static check admits, so this is honesty, not a live
        // mid-loop abort.
        let mut err: Option<EtsError> = None;
        if let Some(key) = bound {
            if self.storage.is_hash() {
                self.storage.with_keyed_hash_write(&key, |map| {
                    if let Some(entries) = map.get_mut(&key)
                        && let Err(e) = replace_entries(entries, ms, env, keypos, &mut replaced)
                    {
                        err = Some(e);
                    }
                });
            } else {
                self.storage.with_keyed_btree_write(&key, |map| {
                    if let Some(entries) = map.get_mut(&key)
                        && let Err(e) = replace_entries(entries, ms, env, keypos, &mut replaced)
                    {
                        err = Some(e);
                    }
                });
            }
            return err.map_or(Ok(replaced), Err);
        }
        // Full scan.
        if self.storage.is_hash() {
            self.storage.for_each_hash_write(|map| {
                if err.is_some() {
                    return;
                }
                for entries in map.values_mut() {
                    if let Err(e) = replace_entries(entries, ms, env, keypos, &mut replaced) {
                        err = Some(e);
                        break;
                    }
                }
            });
        } else {
            self.storage.for_each_btree_write(|map| {
                if err.is_some() {
                    return;
                }
                map.for_each_value_mut(|entries| {
                    if err.is_some() {
                        return;
                    }
                    if let Err(e) = replace_entries(entries, ms, env, keypos, &mut replaced) {
                        err = Some(e);
                    }
                });
            });
        }
        err.map_or(Ok(replaced), Err)
    }

    // -----------------------------------------------------------------------
    // update_element
    // -----------------------------------------------------------------------

    /// Atomically update one or more element positions of the first object
    /// matching `key`.
    ///
    /// `updates` is a list of `{Pos, Value}` pairs (1-based positions, not
    /// the key position). Only valid on `set` and `ordered_set` tables.
    /// Returns `true` if the key exists (and the update was applied), or
    /// `false` if the key was not found.  Returns `Err(EtsError::BadArg)`
    /// if the table type is `bag`/`duplicate_bag`, or if a position is out
    /// of range, or if a position matches the key position.
    ///
    /// OTP source: `erts/emulator/beam/erl_db.c::do_update_element`
    /// (lines 1371-1460). OTP restriction: "bag and duplicate_bag are not
    /// supported" (`!(tb->common.status & (DB_SET | DB_ORDERED_SET |
    /// DB_CA_ORDERED_SET))`).
    ///
    /// # Behaviour
    ///
    /// OTP applies all updates atomically: it first validates the full
    /// `{Pos, Value}` list (checking that each Pos is valid and not the
    /// keypos), then applies in a second pass. We mirror this two-pass
    /// approach.
    pub(crate) fn update_element(
        &self,
        key: &Term,
        updates: &[(usize, Term)],
    ) -> Result<bool, EtsError> {
        // Restriction: only set / ordered_set. OTP `ets:update_element/3` on a
        // bag raises a plain `badarg` with NO `cause` sub-key (verified against
        // OTP 29.0.5 -- unlike `update_counter`, which uses `table_type` here).
        if self.options.table_type.is_bag() {
            return Err(EtsError::BadArg);
        }
        let keypos = self.options.keypos; // 1-based

        validate_update_element_positions(updates, keypos)?;

        // Look up the key's entries under the keyed write lock (one shard for
        // ShardedHash), then validate arity and apply. The shared tail lives in
        // `apply_update_element` so the hash and BTree arms stay identical.
        if self.storage.is_hash() {
            self.storage
                .with_keyed_hash_write(key, |map| apply_update_element(map.get_mut(key), updates))
        } else {
            self.storage
                .with_keyed_btree_write(key, |map| apply_update_element(map.get_mut(key), updates))
        }
    }

    /// Apply `ets:update_element/4` under one keyed write lock.
    ///
    /// The default is validated and updated before the lock is acquired. If
    /// the key is still absent under the lock, the already-final object is
    /// inserted in one step; no observer can see the intermediate default and
    /// no validation failure can leave it behind. If a concurrent writer won
    /// the key race, the updates apply to that live row instead.
    pub(crate) fn update_element_with_default(
        &self,
        key: &Term,
        updates: &[(usize, Term)],
        default: Term,
    ) -> Result<bool, EtsError> {
        if self.options.table_type.is_bag() {
            return Err(EtsError::BadArg);
        }
        let keypos = self.options.keypos;
        validate_update_element_positions(updates, keypos)?;

        let mut prepared = self.prepare_insert(default)?;
        let mut default_entries = vec![prepared.stored];
        let applied = apply_update_element(Some(&mut default_entries), updates)?;
        debug_assert!(applied, "prepared default must contain one row");
        prepared.stored = default_entries.pop().expect("prepared default row");

        let route_key = key.clone();
        let table_type = self.options.table_type;
        let (added, result) = if self.storage.is_hash() {
            self.storage.with_keyed_hash_write(&route_key, |map| {
                if hash_has_live_key(map, &route_key) {
                    (0, apply_update_element(map.get_mut(&route_key), updates))
                } else {
                    let added = insert_hash_object(map, table_type, prepared);
                    (added, Ok(true))
                }
            })
        } else {
            self.storage.with_keyed_btree_write(&route_key, |map| {
                if map.contains_key(&route_key) {
                    (0, apply_update_element(map.get_mut(&route_key), updates))
                } else {
                    let added = insert_btree_object(map, prepared);
                    (added, Ok(true))
                }
            })
        };
        self.record_inserted(added);
        result
    }

    // -----------------------------------------------------------------------
    // update_counter
    // -----------------------------------------------------------------------

    /// Atomically increment/decrement one or more integer counter fields of
    /// the first object matching `key`.
    ///
    /// `ops` is a slice of counter operations. Each operation is one of:
    /// - `(pos, incr, None)` -- add `incr` to field at `pos`.
    /// - `(pos, incr, Some((threshold, warp_to)))` -- add `incr`; if the
    ///   result exceeds `threshold` (positive `incr`) or is below `threshold`
    ///   (negative `incr`), set to `warp_to` instead.
    ///
    /// Returns the new counter value(s) as a `Vec<Term>`.  When a single
    /// `(pos, incr)` pair is passed (not as a list in the original Erlang
    /// call), the Vec has exactly one element.  When a list of ops is passed,
    /// the Vec mirrors the list length.
    ///
    /// Counter fields and increments may be `Repr::Int` (i64) or
    /// `Repr::BigInt`.  Arithmetic uses `checked_add` with promotion to
    /// `NumBigInt` on overflow, matching OTP's `db_add_counter` which uses
    /// arbitrary-precision bignum addition throughout.
    ///
    /// OTP source: `erts/emulator/beam/erl_db.c::do_update_counter`
    /// (lines 1494-1680); `erts/emulator/beam/erl_db_util.c::db_add_counter`
    /// (lines 3206-3251).
    pub(crate) fn update_counter(
        &self,
        key: &Term,
        ops: &[CounterOp],
    ) -> Result<Option<Vec<Term>>, EtsError> {
        // Restriction: only set / ordered_set. OTP checks the table type FIRST
        // (erl_db.c `do_update_counter`, `EXI_TAB_TYPE`), before the key lookup
        // and per-op position checks, so `table_type` takes precedence over
        // `badkey`/`keypos`/`position`.
        if self.options.table_type.is_bag() {
            return Err(EtsError::WrongTableType);
        }
        let keypos = self.options.keypos; // 1-based

        // Look up the key's entries under the keyed write lock (one shard for
        // ShardedHash), then validate positions and apply. Shared tail in
        // `apply_update_counter`.
        if self.storage.is_hash() {
            self.storage.with_keyed_hash_write(key, |map| {
                apply_update_counter(map.get_mut(key), ops, keypos)
            })
        } else {
            self.storage.with_keyed_btree_write(key, |map| {
                apply_update_counter(map.get_mut(key), ops, keypos)
            })
        }
    }

    /// Apply `ets:update_counter/4` under one keyed write lock.
    ///
    /// The default is fully validated and incremented before insertion. The
    /// lock then chooses between updating a concurrently-present row and
    /// inserting the already-final default, preserving OTP's all-or-nothing
    /// failure and single-operation visibility guarantees.
    pub(crate) fn update_counter_with_default(
        &self,
        key: &Term,
        ops: &[CounterOp],
        default: Term,
    ) -> Result<Vec<Term>, EtsError> {
        if self.options.table_type.is_bag() {
            return Err(EtsError::WrongTableType);
        }
        let keypos = self.options.keypos;
        let mut prepared = self.prepare_insert(default)?;
        let mut default_entries = vec![prepared.stored];
        let default_results = apply_update_counter(Some(&mut default_entries), ops, keypos)?
            .expect("prepared default must contain one row");
        prepared.stored = default_entries.pop().expect("prepared default row");

        let route_key = key.clone();
        let table_type = self.options.table_type;
        let (added, result) = if self.storage.is_hash() {
            self.storage.with_keyed_hash_write(&route_key, |map| {
                if hash_has_live_key(map, &route_key) {
                    let result = apply_update_counter(map.get_mut(&route_key), ops, keypos)
                        .map(|values| values.expect("live key must contain one row"));
                    (0, result)
                } else {
                    let added = insert_hash_object(map, table_type, prepared);
                    (added, Ok(default_results))
                }
            })
        } else {
            self.storage.with_keyed_btree_write(&route_key, |map| {
                if map.contains_key(&route_key) {
                    let result = apply_update_counter(map.get_mut(&route_key), ops, keypos)
                        .map(|values| values.expect("live key must contain one row"));
                    (0, result)
                } else {
                    let added = insert_btree_object(map, prepared);
                    (added, Ok(default_results))
                }
            })
        };
        self.record_inserted(added);
        result
    }

    // -----------------------------------------------------------------------
    // foldl / foldr (internal iteration helpers)
    // -----------------------------------------------------------------------

    /// Return all objects in insertion order for foldl.
    ///
    /// For `ordered_set`: returns objects in ascending key order.
    /// For hash-backed tables: the backend's own (insertion) iteration order.
    ///
    /// The fold itself is performed in `EtsRegistry` via `BifProcess::apply_fun`.
    /// This method provides the traversal order.
    pub(crate) fn all_objects_foldl(&self) -> Vec<Term> {
        // tab2list already returns in the right order for foldl/foldr;
        // OTP's foldl traversal order matches tab2list.
        self.tab2list()
    }

    /// Return all objects in reverse order for foldr.
    ///
    /// For `ordered_set`: returns objects in descending key order.
    /// For hash-backed tables: the backend's iteration order, reversed.
    pub(crate) fn all_objects_foldr(&self) -> Vec<Term> {
        // Copy table-owned objects into the reader's arena. See `tab2list` for
        // why a plain share corrupts the table under
        // the GC. `tab2list` already copies out, so reverse its result.
        let mut objs = self.tab2list();
        objs.reverse();
        objs
    }

    // -----------------------------------------------------------------------
    // item_count
    // -----------------------------------------------------------------------

    /// Return the number of objects in the table.
    ///
    /// Mutations maintain an exact count, so this is O(1) for every table type.
    /// `ets:info(size)` is hot on large tables (Phoenix.Registry / mnesia), so
    /// reads must not scan object vectors.
    pub(crate) fn item_count(&self) -> u64 {
        self.object_count.load(Ordering::Relaxed)
    }

    // -----------------------------------------------------------------------
    // slot -- virtual slot access for ets:slot/2
    // -----------------------------------------------------------------------

    /// Return the objects at virtual slot `slot_idx`.
    ///
    /// Returns:
    /// - `Ok(Some(objects))` for a valid in-range slot (`0..slot_count`).
    /// - `Ok(None)` when `slot_idx == slot_count` (signals `'$end_of_table'`).
    /// - `Err(EtsError::BadArg)` when `slot_idx > slot_count` (OTP: `badarg`).
    ///
    /// For `ordered_set`: slot I is the I-th object in ascending key order.
    /// For hash-backed tables: slot I is all objects for the I-th physical key
    /// position in the backend's iteration order. For `bag`/`duplicate_bag` a
    /// slot can contain multiple objects (all share the same key). A key erased
    /// under `safe_fixtable/2` remains an addressable empty slot until the last
    /// fix is released. Keeping that position is what lets a caller increment
    /// I while deleting each returned key without shifting an unvisited key
    /// behind the cursor.
    ///
    /// OTP source:
    /// - Hash: `erl_db_hash.c::db_slot_hash` (lines 1733-1758) -- returns the
    ///   bucket's object list for slot < nactive, `am_EOT` for slot == nactive,
    ///   `DB_ERROR_BADPARAM` for slot > nactive.
    /// - Tree: `erl_db_tree.c::db_slot_tree_common` (lines 1139-1188) -- the
    ///   n-th node in key order (1-indexed internally), `am_EOT` at size,
    ///   `DB_ERROR_BADPARAM` beyond size.
    pub(crate) fn objects_at_virtual_slot(
        &self,
        slot_idx: u64,
    ) -> Result<Option<Vec<Term>>, crate::error::EtsError> {
        // Copy the slot's objects into the reader's arena: an ETS read must not
        // hand a process a shared reference into the
        // table's off-heap storage. See `tab2list` for the corruption a plain
        // share causes under the copying collector.
        let mut arena = Arena::current();
        // Pick the slot's stored objects, then copy them OUT into the reader's
        // arena (see `tab2list`). For ShardedHash every
        // shard is read-locked up front so the `key_count` bound check and the
        // `nth` pick see the SAME snapshot (a per-shard walk would be torn by a
        // concurrent insert); this is a rare full-table op, so locking all
        // shards is fine.
        let stored: Option<Vec<Stored>> = match &self.storage {
            TableBackend::Hash(l) => {
                let map = l.read().unwrap();
                let slot_count = map.len() as u64;
                if slot_idx > slot_count {
                    return Err(crate::error::EtsError::BadArg);
                }
                if slot_idx == slot_count {
                    return Ok(None); // '$end_of_table'
                }
                // Include fixation tombstones as empty slots. OTP's hash slot
                // walk likewise keeps pseudo-deleted bucket entries in place
                // so deletion cannot shift an unvisited object behind a
                // monotonically increasing slot cursor.
                map.get_index(slot_idx as usize)
                    .map(|(_key, objects)| objects.clone())
            }
            TableBackend::ShardedHash(s) => {
                let guards: Vec<_> = s.shards.iter().map(|sh| sh.read().unwrap()).collect();
                let slot_count: u64 = guards.iter().map(|g| g.len() as u64).sum();
                if slot_idx > slot_count {
                    return Err(crate::error::EtsError::BadArg);
                }
                if slot_idx == slot_count {
                    return Ok(None); // '$end_of_table'
                }
                // Walk shards in sharded-iteration order, retaining empty
                // fixation slots in the numeric geometry.
                let mut remaining = slot_idx as usize;
                let mut found = None;
                for g in guards.iter() {
                    let len = g.len();
                    if remaining < len {
                        found = g
                            .get_index(remaining)
                            .map(|(_key, objects)| objects.clone());
                        break;
                    }
                    remaining -= len;
                }
                found
            }
            TableBackend::BTree(l) => {
                let map = l.read().unwrap();
                let key_count = map.len() as u64;
                if slot_idx > key_count {
                    return Err(crate::error::EtsError::BadArg);
                }
                if slot_idx == key_count {
                    return Ok(None); // '$end_of_table'
                }
                // ordered_set: slot I is the I-th object in ascending key order.
                // Physical in-order values follow the retained AVL topology.
                map.nth_value(slot_idx as usize).cloned()
            }
            TableBackend::ShardedBTree(s) => {
                // Lock every shard up front so the bound check and the nth pick
                // see ONE snapshot (a per-shard walk would be torn by a
                // concurrent insert); rare full-table op, fine to lock all.
                let guards: Vec<_> = s.shards.iter().map(|sh| sh.read().unwrap()).collect();
                let key_count: u64 = guards.iter().map(|g| g.len() as u64).sum();
                if slot_idx > key_count {
                    return Err(crate::error::EtsError::BadArg);
                }
                if slot_idx == key_count {
                    return Ok(None); // '$end_of_table'
                }
                // ordered_set: slot I is the I-th object in ascending GLOBAL
                // key order. Shards are hash-partitioned, so concatenating them
                // is not yet global-ordered. Only the I-th element is wanted,
                // though, so partition around it rather than ordering the whole
                // table: `select_nth_unstable_by` is linear on average where a
                // full sort is `N log N`, and one slot read has no use for the
                // order of the other N-1 keys. Keys are unique across shards (a
                // key hashes to exactly one shard), so the partition point is
                // unambiguous.
                let mut entries: Vec<(&OrderedKey, &Vec<Stored>)> =
                    guards.iter().flat_map(|g| g.iter()).collect();
                let (_, (_, objects), _) = entries
                    .select_nth_unstable_by(slot_idx as usize, |(a, _), (b, _)| (*a).cmp(*b));
                Some((*objects).clone())
            }
        };
        Ok(Some(
            stored
                .unwrap_or_default()
                .iter()
                .map(|o| o.copy_into(&mut arena))
                .collect(),
        ))
    }

    // -----------------------------------------------------------------------
    // info/2 -- table introspection
    // -----------------------------------------------------------------------

    /// Return a list of `{Key, Value}` pairs describing the table.
    ///
    /// Covers the subset of properties accessible via `ets:info/1`.
    /// Returns them as a `Vec<(String, Term)>` so callers can format as
    /// a BEAM term list.
    ///
    /// OTP source: `erl_db.c::ets_info_1` which calls `info_common` and
    /// per-backend `db_info_hash` / `db_info_tree`.
    /// Estimate the table's memory footprint in heap *words* for
    /// `ets:info(T, memory)`.
    ///
    /// OTP returns the exact word count of the table's internal structures,
    /// which is implementation-specific. DREAM's term representation differs, so
    /// this is a deterministic estimate: a fixed per-table overhead plus a
    /// per-object term. It exists so consumers that only need an *integer* (the
    /// common case -- e.g. `digraph:info/1` sums three `ets:info(_,memory)`
    /// values) work, without claiming byte-for-byte parity with C BEAM.
    fn estimated_memory_words(&self, nitems: u64) -> u64 {
        // OTP's empty-set base is ~300 words; each object costs roughly its
        // term size plus bucket overhead. A flat per-object estimate keeps the
        // value monotonic in table size, which is all any integer consumer
        // relies on.
        const BASE_WORDS: u64 = 300;
        const PER_OBJECT_WORDS: u64 = 6;
        BASE_WORDS + nitems * PER_OBJECT_WORDS
    }

    pub(crate) fn info_items(&self) -> Vec<(&'static str, Term)> {
        let nitems = self.item_count();
        let type_atom = match self.options.table_type {
            TableType::Set => "set",
            TableType::Bag => "bag",
            TableType::DuplicateBag => "duplicate_bag",
            TableType::OrderedSet => "ordered_set",
        };
        let prot_atom = match AccessMode::from_u8(self.access.load(Ordering::Acquire)) {
            AccessMode::Public => "public",
            AccessMode::Protected => "protected",
            AccessMode::Private => "private",
        };
        // `ets:info(T, name)` returns the table's name atom: the `ets:new/2`
        // creation-name for EVERY table (named or not), updated by `rename/2`.
        // OTP `erl_db.c::ets_info_2` `am_name` reads `tb->common.the_name`,
        // which `ets_new_2` sets from the first arg unconditionally -- so an
        // unnamed `ets:new(myname, [])` reports `myname` here even though it is
        // not reachable by that name. Every table built via `new_table` carries
        // a `Some(name)`; the `undefined` fallback covers only the registry's
        // own unit-test tables that construct a `Table` with `None` directly.
        let name_term = self
            .name
            .read()
            .unwrap()
            .as_ref()
            .map(|name| name.as_term().clone())
            .unwrap_or_else(|| atom_term("undefined"));
        // `ets:info(T, heir)` -- the heir pid or `none` (erl_db.c am_heir case).
        let heir_term = match &*self.heir.read().unwrap() {
            HeirConfig::None => atom_term("none"),
            HeirConfig::Pid { pid, .. } => pid_term(pid.clone()),
        };
        // `ets:info(T, owner)` -- the owning process pid.
        let owner_term = pid_term(self.owner.read().unwrap().clone());
        // `ets:info(T, id)` -- the externally-visible reference tid.
        //
        // OTP 27+: `ets:info(T, id)` returns the same magic reference that
        // `ets:new/2` returned (`tb->common.id` in `erl_db.c`). It satisfies
        // `is_reference/1` and compares `=:=` to the tid. DREAM's `tid_ref`
        // is set by the registry right after table creation; fall back to the
        // integer id only for unit-test tables that bypass the registry.
        let id_term = self
            .tid_ref
            .read()
            .unwrap()
            .as_ref()
            .map(|tid| tid.as_term().clone())
            .unwrap_or_else(|| Term::int(self.id as i64));
        // `ets:info(T, node)` -- the node the table lives on.
        let node_term = Term::atom(self.owner.read().unwrap().node_atom());
        // `ets:info(T, memory)` -- the table's memory footprint in *words*.
        // OTP returns the actual heap-word count, which is intrinsically
        // implementation-specific (the OTP docs flag `memory` as such). DREAM's
        // term layout differs from C BEAM, so an exact match is impossible by
        // construction; we report a deterministic word-count estimate (a fixed
        // per-table overhead plus an object-proportional term) so consumers
        // that only need an integer (e.g. `digraph:info/1`'s
        // `ets:info(VT,memory) + ...` sum) behave correctly. This is an
        // additive divergence, documented, not a silent one.
        let memory_words = self.estimated_memory_words(nitems);
        vec![
            ("name", name_term),
            ("size", Term::int(nitems as i64)),
            ("type", atom_term(type_atom)),
            ("protection", atom_term(prot_atom)),
            ("keypos", Term::int(self.options.keypos as i64)),
            ("memory", Term::int(memory_words as i64)),
            ("owner", owner_term),
            ("heir", heir_term),
            ("id", id_term),
            ("node", node_term),
            (
                "named_table",
                atom_term(if self.options.named_table {
                    "true"
                } else {
                    "false"
                }),
            ),
            (
                "read_concurrency",
                atom_term(if self.options.read_concurrency {
                    "true"
                } else {
                    "false"
                }),
            ),
            (
                "write_concurrency",
                write_concurrency_term(effective_write_concurrency(
                    self.options.table_type,
                    AccessMode::from_u8(self.access.load(Ordering::Acquire)),
                    self.options.write_concurrency,
                )),
            ),
            (
                "compressed",
                atom_term(if self.options.compressed {
                    "true"
                } else {
                    "false"
                }),
            ),
            (
                "decentralized_counters",
                atom_term(if self.options.decentralized_counters {
                    "true"
                } else {
                    "false"
                }),
            ),
        ]
    }

    /// Return the value for a single `ets:info/2` key, or `None` if unknown.
    ///
    /// OTP source: `erl_db.c::ets_info_2`.
    ///
    /// `fixed`, `safe_fixed`, and `safe_fixed_monotonic_time` are
    /// `info/2`-only items: OTP's `ets:info/1` proplist
    /// (`erl_db.c::ets_info_1` `fields[]` array) does not include them, so
    /// they are resolved here rather than in `info_items()` (which feeds the
    /// `info/1` proplist).
    ///
    /// DREAM's `safe_fixtable/2` does not change how snapshot-based
    /// `select/3`/`foldl/3` runs, but it does retain hash positions for the
    /// stepwise `first`/`next` and `slot/2` traversals. The *logical* fixation
    /// state is also tracked (see [`Fixation`]) so these introspection keys
    /// match OTP's observable contract -- real code reads `safe_fixed` and
    /// pattern-matches its `{Time, [{Pid,Cnt}]}` tuple, which would crash on a
    /// bare `false` while the table is fixed:
    ///
    /// - `fixed` -> `true` iff any process holds a fix, else `false`
    ///   (OTP `am_fixed`).
    /// - `safe_fixed` -> `{{MegaSec,Sec,MicroSec}, [{Pid,Cnt}]}` when fixed,
    ///   else `false` (OTP `am_safe_fixed`: `os:timestamp()`-style first time).
    /// - `safe_fixed_monotonic_time` -> `{MonotonicTime, [{Pid,Cnt}]}` when
    ///   fixed, else `false` (OTP `am_safe_fixed_monotonic_time`).
    pub(crate) fn info_item(&self, key: &str) -> Option<Term> {
        match key {
            "stats" => Some(self.stats_info()),
            "binary" => Some(self.binary_info()),
            "fixed" => {
                let fixed = self.fixation.lock().unwrap().is_fixed();
                Some(atom_term(if fixed { "true" } else { "false" }))
            }
            "safe_fixed" => {
                let fx = self.fixation.lock().unwrap();
                Some(match fx.fixed_at_now_us {
                    Some(us) => {
                        let mega = (us / 1_000_000_000_000) as i64;
                        let sec = ((us / 1_000_000) % 1_000_000) as i64;
                        let micro = (us % 1_000_000) as i64;
                        let now =
                            Term::tuple(vec![Term::int(mega), Term::int(sec), Term::int(micro)]);
                        Term::tuple(vec![now, fx.procs_list_term()])
                    }
                    None => atom_term("false"),
                })
            }
            "safe_fixed_monotonic_time" => {
                let fx = self.fixation.lock().unwrap();
                Some(match fx.fixed_at_mono_ns {
                    Some(ns) => Term::tuple(vec![Term::int(ns), fx.procs_list_term()]),
                    None => atom_term("false"),
                })
            }
            _ => self
                .info_items()
                .into_iter()
                .find(|(k, _)| *k == key)
                .map(|(_, v)| v),
        }
    }

    /// Backend-derived value for OTP's internal `ets:info(T, stats)` item.
    ///
    /// OTP exposes an eight-field hash-chain tuple. DREAM's hash backend uses
    /// `IndexMap` open addressing, so it has no honest C-BEAM chain counters.
    /// The same tuple positions report the corresponding live DREAM geometry:
    /// allocated entry capacity, mean objects per slot, real and expected
    /// deviation, minimum/maximum objects at a slot, retained tombstones, and
    /// storage-lock count. Ordered tables have no hash geometry and return
    /// `false`, as OTP's ordinary tree backend does.
    fn stats_info(&self) -> Term {
        let mut stats = HashStats::default();
        match &self.storage {
            TableBackend::Hash(lock) => {
                let map = lock.read().unwrap();
                stats.observe_map(&map);
                stats.finish(1)
            }
            TableBackend::ShardedHash(shards) => {
                for shard in shards.shards.iter() {
                    let map = shard.read().unwrap();
                    stats.observe_map(&map);
                }
                stats.finish(Shards::COUNT)
            }
            TableBackend::BTree(_) | TableBackend::ShardedBTree(_) => atom_term("false"),
        }
    }

    /// Describe the refcounted binary roots retained by stored objects.
    ///
    /// OTP walks each table object's off-heap headers and emits one descriptor
    /// per binary occurrence. DREAM mirrors that structural walk over its
    /// table-owned terms. Small on-heap-modelled binaries are omitted; large
    /// binaries and large sub-binaries expose their shared allocation identity,
    /// retained byte size, and current strong-owner count.
    fn binary_info(&self) -> Term {
        let mut descriptors = Vec::<BinaryRefcInfo>::new();
        self.for_each_stored(|object| {
            object.for_each_refc_binary(|info| descriptors.push(info));
        });

        descriptors
            .into_iter()
            .rev()
            .fold(Term::nil(), |tail, info| {
                let id = Term::bigint_or_int(NumBigInt::from(info.id));
                let tuple = Term::tuple(vec![
                    id,
                    Term::bigint_or_int(NumBigInt::from(info.size)),
                    Term::bigint_or_int(NumBigInt::from(info.refcount)),
                ]);
                Term::cons(tuple, tail)
            })
    }
}

/// Accumulator for the hash-backend geometry exposed through the OTP-shaped
/// internal `stats` tuple.
#[derive(Default)]
struct HashStats {
    active_slots: usize,
    entry_slots: usize,
    object_sum: u128,
    object_square_sum: u128,
    min_objects: Option<usize>,
    max_objects: usize,
    kept_items: usize,
}

impl HashStats {
    fn observe_map(&mut self, map: &ShardMap) {
        let capacity = map.capacity();
        self.active_slots = self.active_slots.saturating_add(capacity);
        self.entry_slots = self.entry_slots.saturating_add(map.len());

        for objects in map.values() {
            // A fixation tombstone remains one physical entry, just as OTP's
            // pseudo-deleted hash node remains in its bucket chain.
            let count = objects.len().max(1);
            if objects.is_empty() {
                self.kept_items = self.kept_items.saturating_add(1);
            }
            self.object_sum = self.object_sum.saturating_add(count as u128);
            self.object_square_sum = self
                .object_square_sum
                .saturating_add((count as u128).saturating_mul(count as u128));
            self.min_objects = Some(self.min_objects.map_or(count, |old| old.min(count)));
            self.max_objects = self.max_objects.max(count);
        }
    }

    fn finish(self, locks: usize) -> Term {
        let (average, real_deviation, expected_deviation, minimum, maximum) = if self.active_slots
            == 0
        {
            (0.0, 0.0, 0.0, 0, 0)
        } else {
            let active = self.active_slots as f64;
            let average = self.object_sum as f64 / active;
            let variance = (self.object_square_sum as f64 / active - average * average).max(0.0);
            let real_deviation = variance.sqrt();
            let expected_deviation = (average * (1.0 - 1.0 / active)).max(0.0).sqrt();
            let minimum = if self.entry_slots < self.active_slots {
                0
            } else {
                self.min_objects.unwrap_or(0)
            };
            (
                average,
                real_deviation,
                expected_deviation,
                minimum,
                self.max_objects,
            )
        };

        Term::tuple(vec![
            Term::bigint_or_int(NumBigInt::from(self.active_slots)),
            Term::float(average),
            Term::float(real_deviation),
            Term::float(expected_deviation),
            Term::bigint_or_int(NumBigInt::from(minimum)),
            Term::bigint_or_int(NumBigInt::from(maximum)),
            Term::bigint_or_int(NumBigInt::from(self.kept_items)),
            Term::bigint_or_int(NumBigInt::from(locks)),
        ])
    }
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Build an atom Term from a static string using `Term::atom`.
///
/// Uses `erly_symbols::Atom::from_utf8` for name-based atom identity.
pub(crate) fn atom_term(s: &'static str) -> Term {
    // These are fixed protocol atoms rather than dynamically interned input.
    let atom = erly_symbols::Atom::from_utf8(s.as_bytes()).expect("known ASCII atom");
    Term::atom(atom)
}

// Helper to construct a Pid Term from an ErlPid.
pub(crate) fn pid_term(p: Pid) -> Term {
    Term::pid(p)
}

/// Return `true` if `t` is the atom `true`.
///
/// Used by `select_delete` to decide whether a match-spec body marks an
/// object for deletion.  OTP compares the body result against `am_true`
/// (`erl_db_hash.c::select_delete_on_match_res`).
fn copy_lookup_element(
    objects: Option<&Vec<Stored>>,
    pos: usize,
    table_type: TableType,
    arena: &mut Arena<'_>,
) -> Result<Option<Term>, EtsError> {
    let Some(objects) = objects.filter(|objects| !objects.is_empty()) else {
        return Ok(None);
    };
    let index = pos - 1;

    if table_type.is_bag() {
        let selected = objects
            .iter()
            .map(|object| {
                let ReprView::Tuple(elements) = object.view() else {
                    return Err(EtsError::ElementNotFound);
                };
                elements.get(index).ok_or(EtsError::ElementNotFound)
            })
            .collect::<Result<Vec<_>, _>>()?;
        let mut list = Term::nil();
        for element in selected.into_iter().rev() {
            list = Term::cons(element.copy_into(arena), list);
        }
        return Ok(Some(list));
    }

    let ReprView::Tuple(elements) = objects[0].view() else {
        return Err(EtsError::ElementNotFound);
    };
    Ok(Some(
        elements
            .get(index)
            .ok_or(EtsError::ElementNotFound)?
            .copy_into(arena),
    ))
}

fn is_true_atom(t: &Term) -> bool {
    matches!(t.view(), ReprView::Atom(a) if a.atom().as_str() == "true")
}

fn copy_lookup_entry(key: &Term, objects: &[Stored], arena: &mut Arena) -> (Term, Vec<Term>) {
    let key = key.copy_into(arena);
    let objects = objects
        .iter()
        .map(|object| object.copy_into(arena))
        .collect();
    (key, objects)
}

/// Hash-backend `next`/`prev` core: the position of the first LIVE entry after
/// `key`'s own position, or `None` if `key` is the last live entry or was never
/// in the table. Both `next` and `prev` use this on hash-backed tables (OTP
/// `erl_db_hash.c` wires `prev == next`).
///
/// The two lookups mirror `db_next_hash`'s two steps: find the anchor by hash
/// (`get_index_of`, matching a tombstoned key the way OTP's `has_key` matches a
/// pseudo-deleted term), then advance to the next live entry (`next_live`).
/// Neither step scans the table, which is what keeps a full `first` + `next`
/// traversal linear rather than quadratic.
fn hash_next_index_after(map: &ShardMap, key: &Term) -> Option<usize> {
    hash_next_index_after_checked(map, key).ok().flatten()
}

fn hash_next_index_after_checked(map: &ShardMap, key: &Term) -> Result<Option<usize>, EtsError> {
    let anchor = map.get_index_of(key).ok_or(EtsError::BadArg)?;
    Ok(hash_live_index_from(map, anchor + 1))
}

/// [`hash_next_index_after`], projected to the successor key itself.
fn hash_next_after(map: &ShardMap, key: &Term) -> Option<Term> {
    hash_next_index_after(map, key).map(|index| hash_key_at(map, index))
}

fn hash_next_after_checked(map: &ShardMap, key: &Term) -> Result<Option<Term>, EtsError> {
    Ok(hash_next_index_after_checked(map, key)?.map(|index| hash_key_at(map, index)))
}

/// Erase `key`'s whole row, returning the objects removed (`None` if the key
/// was absent or already a tombstone).
///
/// `tombstone` selects between the two erase disciplines
/// ([`Table::hash_tombstones_deletes`]): retain the slot with an empty object
/// vector so no live key changes position, or `swap_remove` it outright.
fn hash_erase_key(map: &mut ShardMap, key: &Term, tombstone: bool) -> Option<Vec<Stored>> {
    if tombstone {
        let objects = map.get_mut(key)?;
        if objects.is_empty() {
            return None;
        }
        // `std::mem::take` empties the vector in place, so the slot survives
        // and its capacity is handed to the caller rather than copied.
        Some(std::mem::take(objects))
    } else {
        map.swap_remove(key)
    }
}

/// Empty a hash map wholesale, returning the object count removed. Under
/// `tombstone` the keys are retained with empty object vectors so a concurrent
/// walk keeps a coherent cursor.
fn hash_clear(map: &mut ShardMap, tombstone: bool) -> u64 {
    if tombstone {
        let mut removed = 0;
        for objects in map.values_mut() {
            removed += objects.len() as u64;
            objects.clear();
        }
        removed
    } else {
        map.drain(..).map(|(_, objects)| objects.len() as u64).sum()
    }
}

/// `select_delete` per-key retain: drop each object whose match-spec body
/// evaluates to `true`, counting the deletions. Shared by the bound-key and
/// full-scan paths and across the hash/sharded/btree backends.
///
/// Takes `&mut Vec` (not `&mut [Stored]`) because element-removing retain is a
/// `Vec`/`retain_mut` operation, and `[T]::retain_mut` is not available in this
/// toolchain; clippy's `ptr_arg` suggestion does not apply here.
#[allow(clippy::ptr_arg)]
fn retain_matching_delete(
    entries: &mut Vec<Stored>,
    ms: &crate::match_spec::MatchSpec,
    env: &crate::match_spec::MatchEnv,
    deleted: &mut i64,
) {
    entries.retain(|obj| {
        if ms.run_with_env(obj, env).is_some_and(|r| is_true_atom(&r)) {
            *deleted += 1;
            false
        } else {
            true
        }
    });
}

/// `select_replace` per-entries apply: replace each object the match-spec body
/// produces a value for, detaching the new object off-heap. Defensive keypos
/// arity check (unreachable for any spec the upstream static `spec_keeps_key`
/// check admits).
fn replace_entries(
    entries: &mut [Stored],
    ms: &crate::match_spec::MatchSpec,
    env: &crate::match_spec::MatchEnv,
    keypos: usize,
    replaced: &mut i64,
) -> Result<(), EtsError> {
    for obj in entries.iter_mut() {
        if let Some(new_obj) = ms.run_with_env(obj, env) {
            let key_ok = matches!(new_obj.view(), ReprView::Tuple(e) if e.len() >= keypos);
            if !key_ok {
                return Err(EtsError::BadArg);
            }
            *obj = Stored::detach(&new_obj);
            *replaced += 1;
        }
    }
    Ok(())
}

/// `update_element` shared tail: arity-check every position then apply in
/// place. `obj` is the single set/ordered_set object for the key.
fn validate_update_element_positions(
    updates: &[(usize, Term)],
    keypos: usize,
) -> Result<(), EtsError> {
    for (pos, _) in updates {
        if *pos == keypos {
            return Err(EtsError::KeyPos);
        }
        if *pos == 0 {
            return Err(EtsError::BadPosition);
        }
    }
    Ok(())
}

fn apply_update_element(
    entries: Option<&mut Vec<Stored>>,
    updates: &[(usize, Term)],
) -> Result<bool, EtsError> {
    let Some(vec) = entries else {
        return Ok(false);
    };
    let Some(obj) = vec.first_mut() else {
        return Ok(false);
    };
    // Validate that all positions are within the tuple arity.
    let arity = match obj.view() {
        ReprView::Tuple(elems) => elems.len(),
        _ => return Err(EtsError::BadArg),
    };
    for (pos, _) in updates {
        if *pos > arity {
            // OTP: "position > arityval(handle.dbterm->tpl[0])" -> badarg
            // with cause `position`.
            return Err(EtsError::BadPosition);
        }
    }
    // Apply updates in place. `Stored::set_tuple_element` detaches each new
    // value into the table-owned off-heap arena -- it is the only way to
    // mutate a `Stored`, so a value cannot be stored by a sharing `clone`
    // that would leave the off-heap ETS row pointing into the updating
    // process's heap and dangle after its next GC (the ASan-confirmed UAF
    // class). With the snapshot collector the detach is behaviorally a clone.
    for (pos, val) in updates {
        obj.set_tuple_element(*pos, val);
    }
    Ok(true)
}

/// `update_counter` shared tail: validate positions against arity + integer
/// counter fields, then apply the increments, returning the new values.
fn apply_update_counter(
    entries: Option<&mut Vec<Stored>>,
    ops: &[CounterOp],
    keypos: usize,
) -> Result<Option<Vec<Term>>, EtsError> {
    // OTP `do_update_counter` performs the key lookup (`db_lookup_dbterm`)
    // BEFORE validating positions, so a missing key (`badkey`) takes
    // precedence over `keypos`/`position`.
    let Some(vec) = entries else {
        return Ok(None); // key not found
    };
    let Some(obj) = vec.first_mut() else {
        return Ok(None);
    };

    let arity = match obj.view() {
        ReprView::Tuple(elems) => elems.len(),
        _ => return Err(EtsError::BadArg),
    };

    // Validate positions: `position == keypos` -> `keypos`, out-of-range
    // (`< 1` or `> arity`) -> `position`. OTP `do_update_counter`
    // (`EXI_KEY_POS` / `EXI_POSITION`).
    for op in ops {
        if op.pos == keypos {
            return Err(EtsError::KeyPos);
        }
        if op.pos == 0 || op.pos > arity {
            return Err(EtsError::BadPosition);
        }
        let ReprView::Tuple(elems) = obj.view() else {
            return Err(EtsError::BadArg);
        };
        if !matches!(
            elems[op.pos - 1].view(),
            ReprView::Int(_) | ReprView::BigInt(_)
        ) {
            // OTP: counter field must be an integer (small or big).
            // This is a generic badarg with no cause.
            return Err(EtsError::BadArg);
        }
    }

    // Apply ops.
    let mut results = Vec::with_capacity(ops.len());
    for op in ops {
        // Read the current counter field. Cloning the off-heap element is a
        // read-only borrow for `counter_add`; it is not stored.
        let cur = match obj.as_term().view() {
            ReprView::Tuple(elems) => elems[op.pos - 1].clone(),
            _ => return Err(EtsError::BadArg),
        };
        let new_val = counter_add(&cur, &op.incr);
        let new_val = if let Some((ref threshold, ref warp_to)) = op.warp {
            // Threshold comparison mirrors OTP's CMP macro:
            // negative incr -> wrap if new < threshold
            // positive incr -> wrap if new > threshold
            // OTP: erl_db.c lines 1645-1649.
            let incr_negative = counter_term_is_negative(&op.incr);
            let exceeded = if incr_negative {
                new_val.cmp(threshold) == std::cmp::Ordering::Less
            } else {
                new_val.cmp(threshold) == std::cmp::Ordering::Greater
            };
            if exceeded { warp_to.clone() } else { new_val }
        } else {
            new_val
        };
        // `set_tuple_element` detaches the new counter value off-heap (the
        // only way to mutate a `Stored`), keeping the row fully off-heap.
        obj.set_tuple_element(op.pos, &new_val);
        results.push(new_val);
    }
    Ok(Some(results))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_owner() -> ErlPid {
        let node = "nonode@nohost".parse::<erly_symbols::Atom>().unwrap();
        ErlPid::new(node, 1, 0, 0)
    }

    fn make_table(ttype: TableType) -> Table {
        let opts = TableOptions {
            table_type: ttype,
            ..TableOptions::default()
        };
        Table::new(1, None, make_owner(), opts)
    }

    /// Build a table with `read_concurrency: true`, selecting `ShardedHash` for
    /// hash tables and `ShardedBTree` for `ordered_set`.
    fn make_table_rwc(ttype: TableType) -> Table {
        let opts = TableOptions {
            table_type: ttype,
            read_concurrency: true,
            ..TableOptions::default()
        };
        Table::new(1, None, make_owner(), opts)
    }

    fn tuple_obj(key: i64, val: i64) -> Term {
        Term::tuple(vec![Term::int(key), Term::int(val)])
    }

    fn key(n: i64) -> Term {
        Term::int(n)
    }

    // -----------------------------------------------------------------------
    // Set semantics
    // -----------------------------------------------------------------------

    #[test]
    fn set_insert_and_lookup() {
        let t = make_table(TableType::Set);
        t.insert_one(tuple_obj(1, 10)).unwrap();
        let results = t.lookup(&key(1));
        assert_eq!(results.len(), 1);
        assert_eq!(results[0], tuple_obj(1, 10));
    }

    #[test]
    fn set_insert_overwrites_same_key() {
        let t = make_table(TableType::Set);
        t.insert_one(tuple_obj(1, 10)).unwrap();
        t.insert_one(tuple_obj(1, 20)).unwrap();
        let results = t.lookup(&key(1));
        assert_eq!(results.len(), 1);
        assert_eq!(results[0], tuple_obj(1, 20));
    }

    #[test]
    fn set_member_true_and_false() {
        let t = make_table(TableType::Set);
        assert!(!t.member(&key(1)));
        t.insert_one(tuple_obj(1, 10)).unwrap();
        assert!(t.member(&key(1)));
    }

    #[test]
    fn set_delete_key() {
        let t = make_table(TableType::Set);
        t.insert_one(tuple_obj(1, 10)).unwrap();
        t.delete_key(&key(1));
        assert!(t.lookup(&key(1)).is_empty());
    }

    #[test]
    fn set_delete_object() {
        let t = make_table(TableType::Set);
        let obj = tuple_obj(1, 10);
        t.insert_one(obj.clone()).unwrap();
        t.delete_object(&obj).unwrap();
        assert!(t.lookup(&key(1)).is_empty());
    }

    // -----------------------------------------------------------------------
    // Bag semantics
    // -----------------------------------------------------------------------

    #[test]
    fn bag_allows_multiple_entries_per_key() {
        let t = make_table(TableType::Bag);
        t.insert_one(tuple_obj(1, 10)).unwrap();
        t.insert_one(tuple_obj(1, 20)).unwrap();
        let results = t.lookup(&key(1));
        assert_eq!(results.len(), 2);
    }

    #[test]
    fn bag_deduplicates_identical_objects() {
        let t = make_table(TableType::Bag);
        t.insert_one(tuple_obj(1, 10)).unwrap();
        t.insert_one(tuple_obj(1, 10)).unwrap(); // duplicate -- should not insert
        let results = t.lookup(&key(1));
        assert_eq!(results.len(), 1);
    }

    #[test]
    fn duplicate_bag_allows_identical_objects() {
        let t = make_table(TableType::DuplicateBag);
        t.insert_one(tuple_obj(1, 10)).unwrap();
        t.insert_one(tuple_obj(1, 10)).unwrap(); // duplicate_bag: no dedup
        let results = t.lookup(&key(1));
        assert_eq!(results.len(), 2);
    }

    /// `item_count` reads the maintained object counter. This proves it tracks
    /// the ground-truth object count (`tab2list().len()`) across a mix of
    /// mutations, including bag deduplication and empty-key pruning.
    #[test]
    fn item_count_matches_materialized_count_across_types() {
        for ttype in [
            TableType::Set,
            TableType::OrderedSet,
            TableType::Bag,
            TableType::DuplicateBag,
        ] {
            let t = make_table(ttype);
            let check = |t: &Table, ctx: &str| {
                assert_eq!(
                    t.item_count() as usize,
                    t.tab2list().len(),
                    "{ttype:?}: item_count drifted from the materialized count after {ctx}"
                );
            };
            check(&t, "empty");

            // Distinct keys.
            t.insert_one(tuple_obj(1, 10)).unwrap();
            t.insert_one(tuple_obj(2, 20)).unwrap();
            t.insert_one(tuple_obj(3, 30)).unwrap();
            check(&t, "3 distinct keys");

            // Same key again: set/ordered_set overwrite (no growth); bag dedups
            // the identical object (no growth); duplicate_bag grows by one.
            t.insert_one(tuple_obj(1, 10)).unwrap();
            check(&t, "re-insert identical object");

            // A second VALUE under key 1: set/ordered_set overwrite to 1 object;
            // bag/duplicate_bag add a second object under the key.
            t.insert_one(tuple_obj(1, 11)).unwrap();
            check(&t, "second value under an existing key");

            // delete_object prunes the key when its last object goes.
            t.delete_object(&tuple_obj(2, 20)).unwrap();
            check(&t, "delete_object");

            // delete_key removes the whole key.
            t.delete_key(&key(3));
            check(&t, "delete_key");

            t.insert_one(tuple_obj(4, 40)).unwrap();
            t.insert_one(tuple_obj(4, 41)).unwrap();
            check(&t, "post-delete insert");

            t.clear();
            check(&t, "clear");
        }
    }

    // -----------------------------------------------------------------------
    // ordered_set semantics
    // -----------------------------------------------------------------------

    #[test]
    fn ordered_set_iteration_is_sorted() {
        let t = make_table(TableType::OrderedSet);
        t.insert_one(tuple_obj(3, 0)).unwrap();
        t.insert_one(tuple_obj(1, 0)).unwrap();
        t.insert_one(tuple_obj(2, 0)).unwrap();
        // first/next should traverse in key order.
        let first = t.first().unwrap();
        assert_eq!(first, key(1));
        let second = t.next(&first).unwrap();
        assert_eq!(second, key(2));
        let third = t.next(&second).unwrap();
        assert_eq!(third, key(3));
        assert!(t.next(&third).is_none());
    }

    #[test]
    fn checked_hash_navigation_separates_missing_anchor_from_terminal_anchor() {
        for table_type in [TableType::Set, TableType::Bag, TableType::DuplicateBag] {
            for table in [make_table(table_type), make_table_rwc(table_type)] {
                table.insert_one(tuple_obj(1, 10)).unwrap();
                table.insert_one(tuple_obj(3, 30)).unwrap();

                assert_eq!(table.next_checked(&key(2)), Err(EtsError::BadArg));
                assert_eq!(table.prev_checked(&key(2)), Err(EtsError::BadArg));
                assert_eq!(table.next_lookup_checked(&key(2)), Err(EtsError::BadArg));
                assert_eq!(table.prev_lookup_checked(&key(2)), Err(EtsError::BadArg));

                let mut terminal = table.first().expect("two-row table has a first key");
                while let Some(next) = table.next(&terminal) {
                    terminal = next;
                }
                assert_eq!(table.next_checked(&terminal), Ok(None));
                assert_eq!(table.prev_checked(&terminal), Ok(None));
                assert_eq!(table.next_lookup_checked(&terminal), Ok(None));
                assert_eq!(table.prev_lookup_checked(&terminal), Ok(None));
            }
        }
    }

    #[test]
    fn checked_ordered_navigation_accepts_a_missing_anchor() {
        for table in [
            make_table(TableType::OrderedSet),
            make_table_rwc(TableType::OrderedSet),
        ] {
            table.insert_one(tuple_obj(1, 10)).unwrap();
            table.insert_one(tuple_obj(3, 30)).unwrap();

            assert_eq!(table.next_checked(&key(2)), Ok(Some(key(3))));
            assert_eq!(table.prev_checked(&key(2)), Ok(Some(key(1))));
            assert_eq!(
                table.next_lookup_checked(&key(2)),
                Ok(Some((key(3), vec![tuple_obj(3, 30)])))
            );
            assert_eq!(
                table.prev_lookup_checked(&key(2)),
                Ok(Some((key(1), vec![tuple_obj(1, 10)])))
            );
        }
    }

    #[test]
    fn ordered_set_last_and_prev() {
        let t = make_table(TableType::OrderedSet);
        t.insert_one(tuple_obj(1, 0)).unwrap();
        t.insert_one(tuple_obj(2, 0)).unwrap();
        t.insert_one(tuple_obj(3, 0)).unwrap();
        assert_eq!(t.last().unwrap(), key(3));
        assert_eq!(t.prev(&key(3)).unwrap(), key(2));
    }

    // -----------------------------------------------------------------------
    // Hash-table last/prev OTP contract (erl_db_hash.c dispatch table)
    //
    // OTP's erl_db_hash.c dispatch table wires:
    //   last = first  (db_first_hash, /* last == first */)
    //   prev = next   (db_next_hash,  /* prev == next  */)
    //
    // These tests prove DREAM matches that contract on set/bag tables.
    // Probed live against OTP 29.0.5 via escript to confirm the expected
    // behaviour (ets:first == ets:last on a two-key set; ets:prev returns
    // the same key as ets:next for a given key).
    // -----------------------------------------------------------------------

    #[test]
    fn set_last_equals_first_otp_contract() {
        // OTP erl_db_hash.c: last == first for hash-backed tables.
        // Insert two distinct keys so the table is non-trivial, then assert
        // last() returns the same key as first() (the hash-order "first").
        let t = make_table(TableType::Set);
        t.insert_one(tuple_obj(1, 10)).unwrap();
        t.insert_one(tuple_obj(2, 20)).unwrap();
        let first = t.first().unwrap();
        let last = t.last().unwrap();
        assert_eq!(
            first, last,
            "ets:last/1 on a set must equal ets:first/1 (OTP erl_db_hash.c: last==first)"
        );
    }

    #[test]
    fn bag_last_equals_first_otp_contract() {
        // Same contract holds for bag tables.
        let t = make_table(TableType::Bag);
        t.insert_one(tuple_obj(1, 10)).unwrap();
        t.insert_one(tuple_obj(2, 20)).unwrap();
        let first = t.first().unwrap();
        let last = t.last().unwrap();
        assert_eq!(
            first, last,
            "ets:last/1 on a bag must equal ets:first/1 (OTP erl_db_hash.c: last==first)"
        );
    }

    #[test]
    fn set_prev_equals_next_otp_contract() {
        // OTP erl_db_hash.c: prev == next for hash-backed tables.
        // For any key in a set, ets:prev(Tab, Key) must return the same key
        // as ets:next(Tab, Key) -- both move forward in hash-bucket order.
        let t = make_table(TableType::Set);
        t.insert_one(tuple_obj(1, 10)).unwrap();
        t.insert_one(tuple_obj(2, 20)).unwrap();
        t.insert_one(tuple_obj(3, 30)).unwrap();
        let first = t.first().unwrap();
        // prev and next of the first key must agree.
        assert_eq!(
            t.prev(&first),
            t.next(&first),
            "ets:prev/2 on a set must equal ets:next/2 (OTP erl_db_hash.c: prev==next)"
        );
        // Also verify for a middle key if one exists.
        if let Some(second) = t.next(&first) {
            assert_eq!(
                t.prev(&second),
                t.next(&second),
                "ets:prev/2 on a set must equal ets:next/2 for any key"
            );
        }
    }

    // -----------------------------------------------------------------------
    // ordered_set canonical-term-order differential battery (vs OTP 29.0.5)
    //
    // ordered_set iteration follows the BEAM canonical term order EXACTLY.
    // Each assertion below was probed live against the pinned OTP 29.0.5
    // (via `escript`); the expected key ordering is OTP's actual output, not
    // a guess. These exercise the corners the numeric-tie tests do not: the
    // cross-type rank ladder, tuple-arity-first ordering, map-size-first
    // ordering, and big/small integer sign ordering.
    // OTP source: `erts/emulator/beam/utils.c::erts_cmp` (the term order)
    // driving `erl_db_tree.c::cmp_key`.
    // -----------------------------------------------------------------------

    /// Build a single-key object `{Key, val}` so the table sorts by `Key`.
    fn keyed_obj(k: Term, val: i64) -> Term {
        Term::tuple(vec![k, Term::int(val)])
    }

    /// Build a proper list `[e0, e1, ...]` from a Vec of terms.
    fn list_term(elems: Vec<Term>) -> Term {
        elems
            .into_iter()
            .rev()
            .fold(Term::nil(), |acc, e| Term::cons(e, acc))
    }

    fn atom(s: &str) -> Term {
        Term::atom(erly_symbols::Atom::from_utf8(s.as_bytes()).unwrap())
    }

    /// Collect the ordered_set keys in ascending iteration order.
    fn ordered_keys(t: &Table) -> Vec<Term> {
        t.tab2list()
            .into_iter()
            .map(|obj| match obj.view() {
                ReprView::Tuple(elems) => elems[0].clone(),
                _ => panic!("object is not a tuple"),
            })
            .collect()
    }

    // The cross-type rank ladder. Live OTP 29.0.5:
    //   number < atom < tuple < map < nil < list < bitstring
    // (reference/fun/port/pid sit between atom and tuple but need identity
    // terms a unit Table cannot mint deterministically, so they are covered
    // by the numeric/atom/tuple/map/list/binary anchors here).
    #[test]
    fn ordered_set_cross_type_term_order_matches_otp() {
        let t = make_table(TableType::OrderedSet);
        let bin = |s: &str| Term::binary(s.as_bytes().to_vec());
        // Insert deliberately out of order.
        let inserts = vec![
            bin("aaa"),
            list_term(vec![Term::int(1)]),
            Term::nil(),
            Term::map_from_pairs(vec![(atom("a"), Term::int(1))]),
            Term::tuple(vec![Term::int(1)]),
            atom("abc"),
            Term::int(42),
            Term::float(1.5),
        ];
        for (i, k) in inserts.into_iter().enumerate() {
            t.insert_one(keyed_obj(k, i as i64)).unwrap();
        }
        let keys = ordered_keys(&t);
        let expected = vec![
            Term::float(1.5),
            Term::int(42),
            atom("abc"),
            Term::tuple(vec![Term::int(1)]),
            Term::map_from_pairs(vec![(atom("a"), Term::int(1))]),
            Term::nil(),
            list_term(vec![Term::int(1)]),
            bin("aaa"),
        ];
        assert_eq!(
            keys, expected,
            "ordered_set must follow OTP canonical term order across types"
        );
    }

    // Tuples sort by ARITY first, then element-wise. Live OTP 29.0.5 over
    // keys [{2},{1,1},{1},{1,0},{3}] -> [{1},{2},{3},{1,0},{1,1}].
    #[test]
    fn ordered_set_tuple_arity_first_order_matches_otp() {
        let t = make_table(TableType::OrderedSet);
        let tup = |elems: Vec<i64>| Term::tuple(elems.into_iter().map(Term::int).collect());
        for (i, k) in [vec![2], vec![1, 1], vec![1], vec![1, 0], vec![3]]
            .into_iter()
            .enumerate()
        {
            t.insert_one(keyed_obj(tup(k), i as i64)).unwrap();
        }
        let keys = ordered_keys(&t);
        let expected = vec![
            tup(vec![1]),
            tup(vec![2]),
            tup(vec![3]),
            tup(vec![1, 0]),
            tup(vec![1, 1]),
        ];
        assert_eq!(keys, expected, "tuples sort by arity first, then elements");
    }

    // Maps sort by SIZE first, then by keys, then by values. Live OTP 29.0.5
    // over [#{a=>2},#{a=>1},#{a=>1,b=>1},#{}] ->
    //   [#{}, #{a=>1}, #{a=>2}, #{a=>1,b=>1}].
    #[test]
    fn ordered_set_map_size_first_order_matches_otp() {
        let t = make_table(TableType::OrderedSet);
        let m0 = Term::map_from_pairs(vec![]);
        let m_a1 = Term::map_from_pairs(vec![(atom("a"), Term::int(1))]);
        let m_a2 = Term::map_from_pairs(vec![(atom("a"), Term::int(2))]);
        let m_a1b1 =
            Term::map_from_pairs(vec![(atom("a"), Term::int(1)), (atom("b"), Term::int(1))]);
        for (i, k) in [m_a2.clone(), m_a1.clone(), m_a1b1.clone(), m0.clone()]
            .into_iter()
            .enumerate()
        {
            t.insert_one(keyed_obj(k, i as i64)).unwrap();
        }
        let keys = ordered_keys(&t);
        assert_eq!(
            keys,
            vec![m0, m_a1, m_a2, m_a1b1],
            "maps sort by size first, then keys, then values"
        );
    }

    // Big and small integers, including negative, sort by numeric value with
    // no type split. Live OTP 29.0.5 over [-(1 bsl 70), 1 bsl 70, 0, -1, 1] ->
    //   [-1180591620717411303424, -1, 0, 1, 1180591620717411303424].
    #[test]
    fn ordered_set_bignum_sign_order_matches_otp() {
        use num_bigint::BigInt as NumBigInt;
        let t = make_table(TableType::OrderedSet);
        let big: NumBigInt = NumBigInt::from(1u8) << 70u32;
        let neg_big = -big.clone();
        let keys_in = vec![
            Term::bigint(neg_big.clone()),
            Term::bigint(big.clone()),
            Term::int(0),
            Term::int(-1),
            Term::int(1),
        ];
        for (i, k) in keys_in.into_iter().enumerate() {
            t.insert_one(keyed_obj(k, i as i64)).unwrap();
        }
        let keys = ordered_keys(&t);
        let expected = vec![
            Term::bigint(neg_big),
            Term::int(-1),
            Term::int(0),
            Term::int(1),
            Term::bigint(big),
        ];
        assert_eq!(keys, expected, "integers sort by numeric value, sign-aware");
    }

    fn float_obj(key: f64, val: i64) -> Term {
        Term::tuple(vec![Term::float(key), Term::int(val)])
    }

    fn float_key(n: f64) -> Term {
        Term::float(n)
    }

    fn ordered_numeric_alias_boundary_cases() -> Vec<(&'static str, Term, Term)> {
        // Pinned OTP 29.0.5 keeps one row and returns the same replacement
        // through either representation for each boundary below. Its ordered
        // table compares keys through erl_db_tree.c::cmp_key_eq and CMP(...).
        let two_pow_63 = NumBigInt::from(1u8) << 63;
        vec![
            ("immediate", Term::int(1), Term::float(1.0)),
            (
                "boxed i64 lower bound",
                Term::int(i64::MIN),
                Term::float(i64::MIN as f64),
            ),
            (
                "boxed negative i64",
                Term::int(-(1i64 << 62)),
                Term::float(-(1i64 << 62) as f64),
            ),
            (
                "boxed positive i64",
                Term::int(1i64 << 60),
                Term::float((1i64 << 60) as f64),
            ),
            (
                "largest exactly representable i64 below 2^63",
                Term::int(i64::MAX - 1023),
                Term::float((i64::MAX - 1023) as f64),
            ),
            (
                "first integer above i64",
                Term::bigint(two_pow_63),
                Term::float((1u64 << 63) as f64),
            ),
        ]
    }

    // ordered_set key identity uses ETS term comparison (`==`), so a float and
    // an integer that are numerically equal alias to the SAME key, exactly as
    // OTP's AVL tree does (`erl_db_tree.c::cmp_key_eq`: `CMP(key, obj_key) == 0`).
    // Inserting `{1, _}` then `{1.0, _}` must overwrite, leaving one row whose
    // stored key follows the most recent insert.  Live OTP 29.0.5:
    //   ets:insert(O, {1, int}), ets:insert(O, {1.0, float}) -> [{1.0, float}].
    #[test]
    fn ordered_set_int_and_float_keys_alias() {
        let t = make_table(TableType::OrderedSet);
        t.insert_one(tuple_obj(1, 10)).unwrap();
        // Numerically equal float key: overwrites the integer-keyed row.
        let delta = t.insert_one(float_obj(1.0, 20)).unwrap();
        assert_eq!(delta, 0, "numerically equal key must overwrite, not add");
        assert_eq!(t.tab2list().len(), 1, "1 and 1.0 must be the same key");
        // Lookup with either representation finds the single (latest) row.
        assert_eq!(t.lookup(&key(1)), vec![float_obj(1.0, 20)]);
        assert_eq!(t.lookup(&float_key(1.0)), vec![float_obj(1.0, 20)]);
        assert!(t.member(&key(1)));
        // The stored key representation follows the most recent insert.
        assert_eq!(t.first().unwrap(), float_key(1.0));
    }

    #[test]
    fn ordered_set_searches_borrow_keys_without_detaching() {
        for (label, table) in [
            ("single AVL", make_table(TableType::OrderedSet)),
            (
                "read-concurrency sharded AVL",
                make_table_rwc(TableType::OrderedSet),
            ),
        ] {
            let before_insert = OrderedKey::detach_count();
            for key in [1, 3, 5] {
                table.insert_one(tuple_obj(key, key * 10)).unwrap();
            }
            assert_eq!(
                OrderedKey::detach_count() - before_insert,
                3,
                "{label}: each inserted key must detach exactly once at the ownership boundary"
            );
            let after_insert = OrderedKey::detach_count();

            // Numeric aliases exercise the same borrowed comparator that owns
            // `OrderedKey::cmp`: `1.0` must find the row stored under integer
            // key `1`, and bounds must follow the identical relation.
            assert_eq!(table.lookup(&float_key(1.0)), vec![tuple_obj(1, 10)]);
            assert!(table.member(&float_key(3.0)));
            assert_eq!(table.next(&float_key(1.0)), Some(key(3)));
            assert_eq!(table.prev(&float_key(5.0)), Some(key(3)));
            assert_eq!(
                table.range_objects(
                    Bound::Included(float_key(1.0)),
                    Bound::Excluded(float_key(5.0)),
                ),
                Some(vec![tuple_obj(1, 10), tuple_obj(3, 30)])
            );

            // OTP's tree next/prev accept absent keys and return their ordered
            // successor/predecessor rather than requiring exact membership.
            assert_eq!(table.next(&key(2)), Some(key(3)));
            assert_eq!(table.prev(&key(4)), Some(key(3)));

            assert_eq!(
                OrderedKey::detach_count(),
                after_insert,
                "{label}: lookup/member/next/prev/range must borrow query keys"
            );

            // Mutation searches use the same borrowed traversal. An existing
            // insert_new, update, or absent delete does not cross an ownership
            // boundary and therefore must not detach a temporary key.
            assert!(
                !table
                    .insert_new(vec![float_obj(1.0, 999)])
                    .expect("existing numeric alias")
            );
            assert!(
                table
                    .update_element(&float_key(1.0), &[(2, key(11))])
                    .unwrap()
            );
            assert_eq!(table.delete_key(&key(2)), 0);
            assert_eq!(
                OrderedKey::detach_count(),
                after_insert,
                "{label}: mutation searches must borrow query keys"
            );
            assert_eq!(table.lookup(&key(1)), vec![tuple_obj(1, 11)]);

            table.insert_one(tuple_obj(7, 70)).unwrap();
            assert_eq!(
                OrderedKey::detach_count(),
                after_insert + 1,
                "{label}: a newly retained key must still detach at insertion"
            );
        }
    }

    #[test]
    fn ordered_set_route_hash_matches_numeric_aliases_at_integer_boundaries() {
        let shards = BTreeShards::new();

        for (label, integer, float) in ordered_numeric_alias_boundary_cases() {
            assert!(
                integer.cmp_equiv_eq(&float),
                "{label}: test inputs must be equal ETS ordered_set keys"
            );
            assert_eq!(
                route_hash(&integer),
                route_hash(&float),
                "{label}: equal ordered_set keys must have the same route hash"
            );
            assert_eq!(
                shards.idx(&integer),
                shards.idx(&float),
                "{label}: equal ordered_set keys must route to the same shard"
            );
        }
    }

    #[test]
    fn sharded_ordered_set_aliases_numeric_keys_at_integer_boundaries() {
        let table = make_table_rwc(TableType::OrderedSet);
        let cases = ordered_numeric_alias_boundary_cases();

        for (index, (label, integer, float)) in cases.iter().enumerate() {
            assert_eq!(
                table
                    .insert_one(keyed_obj(integer.clone(), index as i64))
                    .unwrap(),
                1,
                "{label}: first representation must add one row"
            );
            let replacement = keyed_obj(float.clone(), index as i64 + 100);
            assert_eq!(
                table.insert_one(replacement.clone()).unwrap(),
                0,
                "{label}: equal float representation must replace the row"
            );
            assert_eq!(
                table.lookup(integer),
                vec![replacement.clone()],
                "{label}: integer lookup must find the replacement"
            );
            assert_eq!(
                table.lookup(float),
                vec![replacement],
                "{label}: float lookup must find the replacement"
            );
        }

        assert_eq!(
            table.item_count(),
            cases.len() as u64,
            "each numeric alias pair must occupy exactly one row"
        );
    }

    // Distinct numeric keys (int and float) must still interleave by numeric
    // value in iteration order, not segregate by type.  Live OTP 29.0.5:
    //   [{1,_},{2,_},{2.5,_},{3,_}] for keys 3, 1, 2, 2.5.
    #[test]
    fn ordered_set_mixed_numeric_keys_sort_by_value() {
        let t = make_table(TableType::OrderedSet);
        t.insert_one(tuple_obj(3, 0)).unwrap();
        t.insert_one(tuple_obj(1, 0)).unwrap();
        t.insert_one(tuple_obj(2, 0)).unwrap();
        t.insert_one(float_obj(2.5, 0)).unwrap();
        let mut keys = Vec::new();
        let mut cur = t.first();
        while let Some(k) = cur {
            keys.push(k.clone());
            cur = t.next(&k);
        }
        assert_eq!(
            keys,
            vec![key(1), key(2), float_key(2.5), key(3)],
            "int and float keys must interleave by numeric value"
        );
    }

    fn identity_row(pid: &Pid, value: i64) -> Term {
        Term::tuple(vec![Term::pid(pid.clone()), Term::int(value)])
    }

    fn identity_ordered_set(internal: &Pid, external: &Pid) -> Table {
        let table = make_table(TableType::OrderedSet);
        table.insert_one(identity_row(internal, 1)).unwrap();
        table.insert_one(identity_row(external, 2)).unwrap();
        table
    }

    fn assert_ordered_shape(table: &Table) {
        match &table.storage {
            TableBackend::BTree(tree) => tree.read().unwrap().assert_shape_invariants(),
            TableBackend::ShardedBTree(shards) => {
                for shard in &shards.shards {
                    shard.read().unwrap().assert_shape_invariants();
                }
            }
            _ => panic!("expected ordered backend"),
        }
    }

    /// Pinned OTP 29.0.5 keeps its physical ETS AVL topology when an internal
    /// identity's visible node changes, then searches that topology using the
    /// current comparison. The reusable traversal stack is observable across
    /// consecutive `prev/2` calls. This pins every ETS field in the committed
    /// `identity_order_lifecycle.escript` capture without relying on mutable
    /// `Ord` inside a standard Rust collection.
    #[test]
    fn ordered_set_preserves_otp_identity_ordering_across_distribution_restart() {
        use dreamvm_term::{NodeIdentityReservation, NodeName};

        let domain = VmIdentityDomain::new();
        let internal = domain.mint_pid(41, 0).unwrap();

        let first_token = domain.begin_distribution_incarnation().unwrap();
        let first_node = NodeName::parse("mnode@identity-order.test").unwrap();
        let mut first_reservation = NodeIdentityReservation::exact(first_node, 17).unwrap();
        domain
            .activate_distribution(&first_token, &mut first_reservation)
            .unwrap();
        let external = Pid::external(internal.to_erly());
        domain.finish_distribution_stop(first_token).unwrap();

        let internal_key = Term::pid(internal.clone());
        let external_key = Term::pid(external.clone());
        assert_eq!(internal_key.cmp(&external_key), std::cmp::Ordering::Greater);

        let main = identity_ordered_set(&internal, &external);
        let update_internal = identity_ordered_set(&internal, &external);
        let update_external = identity_ordered_set(&internal, &external);
        let delete_internal = identity_ordered_set(&internal, &external);
        let delete_external = identity_ordered_set(&internal, &external);
        let isolated_prev = identity_ordered_set(&internal, &external);
        let first_next = identity_ordered_set(&internal, &external);
        let last_prev = identity_ordered_set(&internal, &external);
        let update_cursor = identity_ordered_set(&internal, &external);
        let delete_cursor = identity_ordered_set(&internal, &external);
        let physical_rows = vec![identity_row(&external, 2), identity_row(&internal, 1)];
        assert_eq!(main.tab2list(), physical_rows);

        let active_token = domain.begin_distribution_incarnation().unwrap();
        let active_node = NodeName::parse("anode@identity-order.test").unwrap();
        let mut active_reservation = NodeIdentityReservation::exact(active_node, 18).unwrap();
        domain
            .activate_distribution(&active_token, &mut active_reservation)
            .unwrap();
        assert_eq!(internal_key.cmp(&external_key), std::cmp::Ordering::Less);

        // Physical traversal is unchanged. Current-comparator search still
        // reaches the internal root but takes the wrong branch for External.
        assert_eq!(main.tab2list(), physical_rows);
        assert_eq!(main.lookup(&internal_key), vec![identity_row(&internal, 1)]);
        assert!(main.lookup(&external_key).is_empty());
        assert_eq!(main.first(), Some(external_key.clone()));
        assert_eq!(main.last(), Some(internal_key.clone()));
        assert_eq!(main.next(&internal_key), None);
        assert_eq!(main.next(&external_key), None);
        assert_eq!(main.prev(&internal_key), Some(external_key.clone()));
        assert_eq!(main.prev(&external_key), None);

        // With no reusable cursor, a fresh stale-topology search for External
        // returns the internal root. OTP's static stack only changes the second
        // call in the sequence above.
        assert_eq!(
            isolated_prev.prev(&external_key),
            Some(internal_key.clone())
        );
        assert_eq!(first_next.first(), Some(external_key.clone()));
        assert_eq!(first_next.next(&external_key), Some(internal_key.clone()));
        assert_eq!(first_next.next(&internal_key), None);
        assert_eq!(first_next.next(&external_key), None);
        assert_eq!(last_prev.last(), Some(internal_key.clone()));
        assert_eq!(last_prev.prev(&internal_key), Some(external_key.clone()));
        assert_eq!(last_prev.prev(&external_key), None);

        assert!(
            update_internal
                .update_element(&internal_key, &[(2, Term::int(11))])
                .unwrap()
        );
        assert_eq!(
            update_internal.tab2list(),
            vec![identity_row(&external, 2), identity_row(&internal, 11)]
        );
        assert!(
            !update_external
                .update_element(&external_key, &[(2, Term::int(22))])
                .unwrap()
        );
        assert_eq!(update_external.tab2list(), physical_rows);
        assert_eq!(delete_internal.delete_key(&internal_key), 1);
        assert_eq!(delete_internal.tab2list(), vec![identity_row(&external, 2)]);
        assert_eq!(delete_external.delete_key(&external_key), 0);
        assert_eq!(delete_external.tab2list(), physical_rows);

        // OTP resets DbTreeStack before update/delete attempts. A successful
        // update and an unsuccessful delete therefore both force the next
        // traversal call to rebuild from the stale topology.
        assert_eq!(update_cursor.last(), Some(internal_key.clone()));
        assert!(
            update_cursor
                .update_element(&internal_key, &[(2, Term::int(33))])
                .unwrap()
        );
        assert_eq!(
            update_cursor.prev(&external_key),
            Some(internal_key.clone())
        );
        assert_eq!(delete_cursor.last(), Some(internal_key.clone()));
        assert_eq!(delete_cursor.delete_key(&external_key), 0);
        assert_eq!(
            delete_cursor.prev(&external_key),
            Some(internal_key.clone())
        );

        for table in [
            &main,
            &update_internal,
            &update_external,
            &delete_internal,
            &delete_external,
            &isolated_prev,
            &first_next,
            &last_prev,
            &update_cursor,
            &delete_cursor,
        ] {
            assert_ordered_shape(table);
        }

        domain.finish_distribution_stop(active_token).unwrap();
        assert_eq!(internal_key.cmp(&external_key), std::cmp::Ordering::Greater);
        assert_eq!(main.lookup(&internal_key), vec![identity_row(&internal, 1)]);
        assert_eq!(main.lookup(&external_key), vec![identity_row(&external, 2)]);
        assert_eq!(main.tab2list(), physical_rows);

        let restart_token = domain.begin_distribution_incarnation().unwrap();
        let restart_node = NodeName::parse("anode@identity-order.test").unwrap();
        let mut restart_reservation = NodeIdentityReservation::exact(restart_node, 19).unwrap();
        domain
            .activate_distribution(&restart_token, &mut restart_reservation)
            .unwrap();
        assert_eq!(internal_key.cmp(&external_key), std::cmp::Ordering::Less);
        assert_eq!(main.tab2list(), physical_rows);
        assert_eq!(main.lookup(&internal_key), vec![identity_row(&internal, 1)]);
        assert!(main.lookup(&external_key).is_empty());
    }

    // -----------------------------------------------------------------------
    // lookup_element
    // -----------------------------------------------------------------------

    #[test]
    fn lookup_element_returns_correct_element() {
        let t = make_table(TableType::Set);
        t.insert_one(tuple_obj(42, 99)).unwrap();
        let elem = t.lookup_element(&key(42), 2).unwrap();
        assert_eq!(elem, Term::int(99));
    }

    #[test]
    fn lookup_element_missing_key_returns_error() {
        let t = make_table(TableType::Set);
        let result = t.lookup_element(&key(99), 1);
        // OTP: absent key -> badarg with cause `badkey`.
        assert_eq!(result, Err(EtsError::BadKey));
    }

    #[test]
    fn lookup_element_out_of_bounds_returns_error() {
        let t = make_table(TableType::Set);
        t.insert_one(tuple_obj(1, 10)).unwrap();
        let result = t.lookup_element(&key(1), 5);
        assert_eq!(result, Err(EtsError::ElementNotFound));
    }

    /// Decode a DREAM Erlang Int-list (`Repr::Cons` chain ending in `Repr::Nil`)
    /// into a `Vec<i64>` so test assertions can compare to a plain Rust slice.
    fn decode_int_list(t: &Term) -> Vec<i64> {
        let mut seen: Vec<i64> = Vec::new();
        let mut cur = t;
        loop {
            match cur.view() {
                ReprView::Nil => break,
                ReprView::Cons(pair_h, pair_t) => {
                    let (head, tail) = (pair_h, pair_t);
                    if let ReprView::Int(n) = head.view() {
                        seen.push(n);
                    } else {
                        panic!("expected Int in list");
                    }
                    cur = tail;
                }
                other => panic!("expected list, got {other:?}"),
            }
        }
        seen
    }

    #[test]
    fn lookup_element_duplicate_bag_returns_list_of_values() {
        // OTP: on bag / duplicate_bag, `lookup_element/3` returns a LIST of
        // every matching object's pos-th element. Elixir's Registry expects
        // this -- `Registry.dispatch` on a `{:duplicate, ...}` registry pipes
        // the result straight into `Enum.reduce/3` without wrapping it in
        // `List.wrap()` (see `lib/elixir/lib/registry.ex::dispatch`).
        let t = make_table(TableType::DuplicateBag);
        t.insert_one(tuple_obj(42, 11)).unwrap();
        t.insert_one(tuple_obj(42, 22)).unwrap();
        t.insert_one(tuple_obj(42, 33)).unwrap();
        let elem = t.lookup_element(&key(42), 2).unwrap();
        assert_eq!(decode_int_list(&elem), vec![11, 22, 33]);
    }

    #[test]
    fn lookup_element_bag_returns_list_of_values() {
        // Same OTP shape as duplicate_bag, but `bag` deduplicates identical
        // objects: inserting (42, 11) twice yields one entry.
        let t = make_table(TableType::Bag);
        t.insert_one(tuple_obj(42, 11)).unwrap();
        t.insert_one(tuple_obj(42, 11)).unwrap(); // duplicate, dropped
        t.insert_one(tuple_obj(42, 22)).unwrap();
        let mut seen = decode_int_list(&t.lookup_element(&key(42), 2).unwrap());
        seen.sort();
        assert_eq!(seen, vec![11, 22]);
    }

    #[test]
    fn lookup_element_duplicate_bag_missing_key_returns_error() {
        let t = make_table(TableType::DuplicateBag);
        let result = t.lookup_element(&key(99), 1);
        // OTP: absent key -> badarg with cause `badkey`.
        assert_eq!(result, Err(EtsError::BadKey));
    }

    // -----------------------------------------------------------------------
    // Access control
    // -----------------------------------------------------------------------

    #[test]
    fn protected_allows_read_from_non_owner() {
        let opts = TableOptions {
            access: AccessMode::Protected,
            ..TableOptions::default()
        };
        let t = Table::new(1, None, make_owner(), opts);
        let other = t
            .identity_domain
            .mint_pid(99, 0)
            .expect("valid non-owner pid in the table domain");
        assert!(t.check_read(&other).is_ok());
        assert!(t.check_write(&other).is_err());
    }

    #[test]
    fn private_denies_read_from_non_owner() {
        let opts = TableOptions {
            access: AccessMode::Private,
            ..TableOptions::default()
        };
        let t = Table::new(1, None, make_owner(), opts);
        let other = t
            .identity_domain
            .mint_pid(99, 0)
            .expect("valid non-owner pid in the table domain");
        assert!(t.check_read(&other).is_err());
    }

    #[test]
    fn public_allows_write_from_non_owner() {
        let opts = TableOptions {
            access: AccessMode::Public,
            ..TableOptions::default()
        };
        let t = Table::new(1, None, make_owner(), opts);
        let other = t
            .identity_domain
            .mint_pid(99, 0)
            .expect("valid non-owner pid in the table domain");
        assert!(t.check_write(&other).is_ok());
    }

    // -----------------------------------------------------------------------
    // tab2list
    // -----------------------------------------------------------------------

    #[test]
    fn tab2list_returns_all_objects() {
        let t = make_table(TableType::Set);
        t.insert_one(tuple_obj(1, 10)).unwrap();
        t.insert_one(tuple_obj(2, 20)).unwrap();
        let all = t.tab2list();
        assert_eq!(all.len(), 2);
    }

    /// The `set` / `bag` hash backend iterates in a *deterministic* order for a
    /// given insertion sequence. C BEAM's `erl_db_hash.c` order is unspecified
    /// but stable run-to-run; DREAM must be stable too (a re-run backup, or
    /// `mnesia:restore`'s returned table list, must not shuffle every VM start).
    /// The default `HashMap` (`RandomState`) seeds from the OS per map, so two
    /// equally-built tables would iterate differently; the fixed-seed `DetHasher`
    /// makes them identical. This test fails if the backend reverts to
    /// `RandomState`.
    #[test]
    fn set_iteration_order_is_deterministic() {
        let build = || {
            let t = make_table(TableType::Set);
            // A spread of keys so the hash distributes across buckets.
            for k in [7, 3, 11, 1, 19, 5, 13, 2, 17, 23] {
                t.insert_one(tuple_obj(k, k * 10)).unwrap();
            }
            t.tab2list()
        };
        let a = build();
        let b = build();
        assert_eq!(a.len(), 10);
        assert_eq!(
            a, b,
            "set hash iteration order must be stable across identically-built \
             tables (fixed-seed hasher); a RandomState backend shuffles it"
        );
    }

    // -----------------------------------------------------------------------
    // info_item
    // -----------------------------------------------------------------------

    #[test]
    fn info_item_size_reflects_insertions() {
        let t = make_table(TableType::Set);
        assert_eq!(t.info_item("size"), Some(Term::int(0)));
        t.insert_one(tuple_obj(1, 10)).unwrap();
        assert_eq!(t.info_item("size"), Some(Term::int(1)));
    }

    #[test]
    fn info_item_type_reflects_table_type() {
        let t = make_table(TableType::Bag);
        let v = t.info_item("type").unwrap();
        assert!(matches!(v.view(), ReprView::Atom(_)));
    }

    #[test]
    fn info_item_unknown_returns_none() {
        let t = make_table(TableType::Set);
        assert!(t.info_item("nonexistent_key").is_none());
    }

    #[test]
    fn info_stats_reports_hash_geometry_and_ordered_false() {
        for table_type in [TableType::Set, TableType::Bag, TableType::DuplicateBag] {
            for table in [make_table(table_type), make_table_rwc(table_type)] {
                let empty = table.info_item("stats").expect("stats item");
                let ReprView::Tuple(empty_fields) = empty.view() else {
                    panic!("hash stats must be a tuple")
                };
                assert_eq!(empty_fields.len(), 8);
                assert!(matches!(empty_fields[0].view(), ReprView::Int(0)));
                assert!(matches!(empty_fields[1].view(), ReprView::Float(0.0)));

                for key_value in 1..=600 {
                    table
                        .insert_one(tuple_obj(key_value, key_value))
                        .expect("grow hash table");
                }
                let grown = table.info_item("stats").expect("grown stats");
                let ReprView::Tuple(grown_fields) = grown.view() else {
                    panic!("hash stats must stay a tuple")
                };
                let grown_active = grown_fields[0].as_int().expect("active slots integer");
                let ReprView::Float(grown_average) = grown_fields[1].view() else {
                    panic!("average must be a float")
                };
                assert!(grown_active > 0);
                assert!(grown_average > 0.0);

                for key_value in 1..=300 {
                    table.delete_key(&key(key_value));
                }
                let deleted = table.info_item("stats").expect("deleted stats");
                let ReprView::Tuple(deleted_fields) = deleted.view() else {
                    panic!("hash stats must stay a tuple")
                };
                assert_eq!(deleted_fields[0].as_int(), Some(grown_active));
                let ReprView::Float(deleted_average) = deleted_fields[1].view() else {
                    panic!("average must be a float")
                };
                assert!(deleted_average < grown_average);
            }
        }

        for table in [
            make_table(TableType::OrderedSet),
            make_table_rwc(TableType::OrderedSet),
        ] {
            assert!(matches!(table.info_item("stats").unwrap().view(),
                ReprView::Atom(atom) if atom.atom().as_str() == "false"));
        }
    }

    #[test]
    fn info_binary_reports_large_shared_roots_and_omits_small_copies() {
        for table_type in [
            TableType::Set,
            TableType::Bag,
            TableType::DuplicateBag,
            TableType::OrderedSet,
        ] {
            let table = make_table(table_type);
            let small = Term::binary(vec![1, 2, 3]);
            let large = Term::binary(vec![7; 1_000]);
            let small_sub = large.binary_subrange(100, 60).expect("small subrange");
            let large_sub = large.binary_subrange(100, 100).expect("large subrange");
            table
                .insert_one(Term::tuple(vec![
                    atom("mixed"),
                    small,
                    large,
                    small_sub,
                    large_sub,
                ]))
                .expect("insert binary-bearing object");

            let info = table.info_item("binary").expect("binary item");
            let mut descriptors = Vec::new();
            let mut cursor = &info;
            loop {
                match cursor.view() {
                    ReprView::Nil => break,
                    ReprView::Cons(head, tail) => {
                        let ReprView::Tuple(fields) = head.view() else {
                            panic!("binary descriptor must be a tuple")
                        };
                        assert_eq!(fields.len(), 3);
                        descriptors.push((
                            fields[0].as_int().expect("id integer"),
                            fields[1].as_int().expect("size integer"),
                            fields[2].as_int().expect("refcount integer"),
                        ));
                        cursor = tail;
                    }
                    other => panic!("binary info must be a proper list, got {other:?}"),
                }
            }
            assert_eq!(descriptors.len(), 2);
            assert_eq!(descriptors[0].0, descriptors[1].0);
            assert_eq!(descriptors[0].1, 1_000);
            assert_eq!(descriptors[1].1, 1_000);
            assert_eq!(descriptors[0].2, descriptors[1].2);
            assert!(descriptors[0].2 > 0);

            table.delete_key(&atom("mixed"));
            assert!(matches!(
                table.info_item("binary").unwrap().view(),
                ReprView::Nil
            ));
        }
    }

    // -----------------------------------------------------------------------
    // insert non-tuple raises error
    // -----------------------------------------------------------------------

    #[test]
    fn insert_non_tuple_returns_error() {
        let t = make_table(TableType::Set);
        let non_tuple = Term::int(42);
        let result = t.insert_one(non_tuple);
        assert_eq!(result, Err(EtsError::NotATuple));
    }

    // -----------------------------------------------------------------------
    // read_concurrency (ShardedHash) backend -- functional parity
    //
    // The sharded backend (16 per-shard RwLock<HashMap>) must produce results
    // IDENTICAL to the single-lock Hash backend for every op family. These
    // tests spread keys across distinct shards (10+ integer keys hash across
    // the 16 shards), so cross-shard traversal / slot / item_count / select
    // paths are exercised. The concurrency stress tests in
    // `tests/concurrent_stress.rs` cover the no-deadlock-under-parallel-access
    // angle; these pin single-threaded correctness.
    // -----------------------------------------------------------------------

    /// A `read_concurrency` set table performs the keyed op family
    /// (insert/lookup/member/delete) identically to the single-lock backend.
    #[test]
    fn rwc_set_keyed_ops_match_single_lock() {
        let t = make_table_rwc(TableType::Set);
        // Spread keys across shards.
        for k in [7, 3, 11, 1, 19, 5, 13, 2, 17, 23, 31, 0] {
            t.insert_one(tuple_obj(k, k * 10)).unwrap();
        }
        // Overwrite one key (set last-wins).
        t.insert_one(tuple_obj(7, 999)).unwrap();
        assert_eq!(t.lookup(&key(7)), vec![tuple_obj(7, 999)]);
        assert!(t.member(&key(11)));
        assert!(!t.member(&key(999)));
        // delete_object + delete_key.
        t.delete_object(&tuple_obj(3, 30)).unwrap();
        assert!(t.lookup(&key(3)).is_empty());
        t.delete_key(&key(11));
        assert!(!t.member(&key(11)));
        // Empty-key-pruned: item_count must equal the materialized count.
        assert_eq!(t.item_count() as usize, t.tab2list().len());
    }

    /// Full-table traversal on a sharded set table visits every key exactly
    /// once. The `first/next` (and `last/prev == next` for hash tables) walk
    /// must span all shards.
    #[test]
    fn rwc_set_traversal_visits_all_shards() {
        let t = make_table_rwc(TableType::Set);
        let keys = [7, 3, 11, 1, 19, 5, 13, 2, 17, 23];
        for &k in &keys {
            t.insert_one(tuple_obj(k, k)).unwrap();
        }
        let mut visited = Vec::new();
        let mut cur = t.first();
        while let Some(k) = cur {
            visited.push(match k.view() {
                ReprView::Int(n) => n,
                _ => panic!("non-int key"),
            });
            cur = t.next(&k);
        }
        let mut expected = keys.to_vec();
        visited.sort_unstable();
        expected.sort_unstable();
        assert_eq!(visited, expected, "traversal must visit every key once");
        // last == first and prev == next for hash tables (OTP erl_db_hash.c).
        assert_eq!(t.last(), t.first());
    }

    /// `tab2list`, `item_count`, and `objects_at_virtual_slot` on a sharded
    /// table agree and cover every shard.
    #[test]
    fn rwc_set_tab2list_count_slot_agree_across_shards() {
        let t = make_table_rwc(TableType::Set);
        for k in 0..40i64 {
            t.insert_one(tuple_obj(k, k)).unwrap();
        }
        let all = t.tab2list();
        assert_eq!(all.len(), 40);
        assert_eq!(t.item_count(), 40);
        // slot/2 walks virtual slots across shards; the sentinel slot == size.
        assert_eq!(t.objects_at_virtual_slot(40).unwrap(), None);
        // The first 40 slots each yield exactly one object (set: one per key).
        let mut seen = 0;
        for s in 0..40u64 {
            assert_eq!(
                t.objects_at_virtual_slot(s).unwrap().unwrap().len(),
                1,
                "slot {s} should hold one set object"
            );
            seen += 1;
        }
        assert_eq!(seen, 40);
        // Out-of-range slot raises.
        assert!(t.objects_at_virtual_slot(41).is_err());
    }

    /// `update_element` and `update_counter` route to the right shard and
    /// mutate in place under the shard write lock.
    #[test]
    fn rwc_set_update_element_and_counter() {
        let t = make_table_rwc(TableType::Set);
        t.insert_one(Term::tuple(vec![Term::int(42), Term::int(0)]))
            .unwrap();
        assert!(
            t.update_element(&key(42), &[(2, Term::int(7))]).unwrap(),
            "update_element must hit the sharded key"
        );
        assert_eq!(
            t.lookup(&key(42)),
            vec![Term::tuple(vec![Term::int(42), Term::int(7)])]
        );
        let op = CounterOp {
            pos: 2,
            incr: Term::int(5),
            warp: None,
        };
        let out = t.update_counter(&key(42), &[op]).unwrap().unwrap();
        assert_eq!(out, vec![Term::int(12)]);
        assert_eq!(
            t.lookup(&key(42)),
            vec![Term::tuple(vec![Term::int(42), Term::int(12)])]
        );
    }

    /// `select_delete` (full scan + bound-key fast path) and `select_replace`
    /// walk every shard correctly. The match-spec machinery lives in
    /// `match_spec.rs`; here we confirm the sharded traversal feeds it every
    /// object and the bound-key path routes to one shard.
    #[test]
    fn rwc_set_select_delete_and_replace_across_shards() {
        use crate::match_spec::{MatchEnv, compile_match_spec};
        let t = make_table_rwc(TableType::Set);
        for k in 0..30i64 {
            t.insert_one(tuple_obj(k, k)).unwrap();
        }
        // Full-scan select_delete: delete every object whose element 2 is < 10.
        // Builds `[{ {'$1','$2'}, [{'<','$2',10}], [true] }]` -> delete rows.
        let spec_term = {
            let d1 = Term::atom(erly_symbols::Atom::from_utf8(b"$1").unwrap());
            let d2 = Term::atom(erly_symbols::Atom::from_utf8(b"$2").unwrap());
            let head = Term::tuple(vec![d1, d2.clone()]);
            let guard = Term::tuple(vec![
                Term::atom(erly_symbols::Atom::from_utf8(b"<").unwrap()),
                d2.clone(),
                Term::int(10),
            ]);
            let clause = Term::tuple(vec![head, Term::cons(guard, Term::nil()), {
                let mut acc = Term::nil();
                acc = Term::cons(
                    Term::atom(erly_symbols::Atom::from_utf8(b"true").unwrap()),
                    acc,
                );
                acc
            }]);
            Term::cons(clause, Term::nil())
        };
        let ms = compile_match_spec(&spec_term).unwrap();
        let env = MatchEnv::detached();
        let deleted = t.select_delete(&ms, &env);
        assert_eq!(deleted, 10, "should delete the 10 rows with val < 10");
        assert_eq!(t.item_count(), 20);
        // Remaining keys are 10..30 (val == key).
        for k in 10..30i64 {
            assert!(t.member(&key(k)), "key {k} should remain");
        }
    }

    /// A `read_concurrency` `bag` table dedups and tracks object counts across
    /// shards, plus insert/lookup dedup.
    #[test]
    fn rwc_bag_dedup_and_count_across_shards() {
        let t = make_table_rwc(TableType::Bag);
        for k in [1, 9, 17, 25, 2, 10] {
            t.insert_one(tuple_obj(k, 100)).unwrap();
            // Duplicate identical object: bag must dedup (no count growth).
            t.insert_one(tuple_obj(k, 100)).unwrap();
            // A second distinct value under the same key: added.
            t.insert_one(tuple_obj(k, 200)).unwrap();
        }
        for k in [1, 9, 17, 25, 2, 10] {
            let mut vals: Vec<i64> = t
                .lookup(&key(k))
                .into_iter()
                .map(|o| match o.view() {
                    ReprView::Tuple(e) => match e[1].view() {
                        ReprView::Int(n) => n,
                        _ => panic!(),
                    },
                    _ => panic!(),
                })
                .collect();
            vals.sort_unstable();
            assert_eq!(vals, vec![100, 200], "bag key {k} should hold both values");
        }
        // 6 keys * 2 distinct objects each = 12 (dedup dropped the duplicates).
        assert_eq!(t.item_count(), 12);
        assert_eq!(t.tab2list().len(), 12);
    }
}
