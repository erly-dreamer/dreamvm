//! Intern atom names into per-VM tables and resolve them by index.
//!
//! Each DREAM VM owns an [`AtomTable`] that records the atom names it has
//! admitted and enforces a configurable cap on how many it will accept.
//! [`AtomTable::intern`] returns the canonical [`AtomIndex`] for a name,
//! creating it on first use, so the same name always resolves to the same
//! index for the life of the process. Atoms name tags, modules, functions,
//! and map keys throughout the VM; interning them once and referring to them
//! by a compact index keeps term storage small and comparison cheap.
//!
//! # Example
//!
//! ```
//! use dreamvm_atom_table::{AtomLimit, AtomTable};
//!
//! let table = AtomTable::default();
//! let ok = table.intern("ok").unwrap();
//! let also_ok = table.intern("ok").unwrap();
//! assert_eq!(ok, also_ok); // same name resolves to the same index
//! assert_eq!(table.len(), 1); // intern is idempotent
//! assert_eq!(table.by_name("ok"), Some(ok));
//!
//! // A checked limit mirrors OTP's `+t` configuration domain.
//! let small = AtomLimit::new(8_192).unwrap();
//! let bounded = AtomTable::with_limit(small);
//! assert_eq!(bounded.capacity(), 8_192);
//! ```
//!
//! # Background: why the VM interns atoms
//!
//! On the BEAM an atom is a named constant with process-wide identity: the
//! literal `ok` means the same thing in every process on a node. Rather than
//! copying and comparing the string `"ok"` at every use, the runtime stores
//! each name once and hands out a small integer index. DREAM does the same:
//! the process-wide [`atom_registry`] in `dreamvm-term` holds the name-to-index
//! map, and this crate records which of those identities a single VM is
//! allowed to use. [`AtomIndex`] is the handle a term carries; it is cheap to
//! copy and compares by identity.
//!
//! # Main types
//!
//! - [`AtomTable`] is the per-VM interned-string store. All of its methods
//!   take `&self`; it is `Send + Sync` and safe to share across scheduler
//!   threads.
//! - [`AtomLimit`] checks a VM-level atom cap against OTP's `+t` contract
//!   (8,192 through 16,777,216).
//! - [`AtomTableError`] and [`AtomTableConfigError`] report a full table, an
//!   overlong name, or an out-of-range capacity.
//!
//! # Related crates
//!
//! - [`dreamvm_term`] defines [`AtomIndex`] and the process-wide
//!   [`atom_registry`] that backs every immediate atom term.
//! - `erly-symbols` owns the canonical [`Atom`] identity; DREAM wraps it and
//!   does not fork it.
//!
//! # Runtime stance and limitations
//!
//! This crate is pure data: no I/O, no async runtime, no scheduler. State is
//! held in sharded `RwLock`s so reads and writes from multiple threads stay
//! consistent. A separate append-only inventory records this VM's admission
//! order for diagnostics; it never assigns identity. Atoms are append-only and
//! are never garbage-collected, matching OTP. The table does not isolate
//! hostile tenants: co-resident VMs share one process-wide registry, so a VM
//! that admits many disjoint names can exhaust that shared representation
//! independently of its own cap.

use std::hash::{Hash, Hasher};
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{RwLock, RwLockReadGuard, RwLockWriteGuard};

use rustc_hash::FxHashMap;
use rustc_hash::FxHasher;

use dreamvm_alloc::{AccountingContext, AllocationCategory};
use dreamvm_term::atom_registry::AtomRegistryError;
use dreamvm_term::{AtomIndex, atom_registry};
use erly_symbols::Atom;

// ---------------------------------------------------------------------------
// Constants
// ---------------------------------------------------------------------------

/// Number of shards. Must be a power of two.
const SHARD_COUNT: usize = 16;
const SHARD_MASK: u64 = (SHARD_COUNT as u64) - 1;

/// OTP's default maximum atom count.
pub const DEFAULT_CAPACITY: u32 = AtomLimit::DEFAULT.get();

/// Number of distinct indices representable by the 24-bit atom field.
pub const MAX_CAPACITY: u32 = AtomLimit::MAX;

// ---------------------------------------------------------------------------
// Public types
// ---------------------------------------------------------------------------

/// A checked atom-count limit for one VM.
///
/// OTP accepts `+t` values from 8,192 upward. DREAM's packed atom term has a
/// 24-bit index, so one VM cannot admit more than 16,777,216 distinct names.
/// The process-wide packed-identity registry has the same aggregate ceiling;
/// co-resident VMs still apply this limit independently.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct AtomLimit(u32);

impl AtomLimit {
    /// Smallest atom limit accepted by OTP's `+t` contract.
    pub const MIN: u32 = 8_192;
    /// OTP's default atom limit.
    pub const DEFAULT: Self = Self(1_048_576);
    /// Largest atom limit supported by DREAM's packed atom representation.
    pub const MAX: u32 = 1 << 24;

    /// Validate a per-VM atom limit.
    ///
    /// # Errors
    ///
    /// Returns [`AtomLimitError`] when `limit` is outside the inclusive range
    /// from [`Self::MIN`] through [`Self::MAX`].
    pub const fn new(limit: u32) -> Result<Self, AtomLimitError> {
        if limit < Self::MIN || limit > Self::MAX {
            Err(AtomLimitError { limit })
        } else {
            Ok(Self(limit))
        }
    }

    /// Return the numeric atom limit.
    #[must_use]
    pub const fn get(self) -> u32 {
        self.0
    }
}

impl Default for AtomLimit {
    fn default() -> Self {
        Self::DEFAULT
    }
}

impl TryFrom<u32> for AtomLimit {
    type Error = AtomLimitError;

    fn try_from(value: u32) -> Result<Self, Self::Error> {
        Self::new(value)
    }
}

impl From<AtomLimit> for u32 {
    fn from(value: AtomLimit) -> Self {
        value.get()
    }
}

/// Error returned when an atom-count limit is not valid.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct AtomLimitError {
    limit: u32,
}

impl AtomLimitError {
    /// Return the rejected numeric limit.
    #[must_use]
    pub const fn limit(self) -> u32 {
        self.limit
    }
}

impl std::fmt::Display for AtomLimitError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "the atom limit must be between {} and {}, got {}",
            AtomLimit::MIN,
            AtomLimit::MAX,
            self.limit
        )
    }
}

impl std::error::Error for AtomLimitError {}

/// An invalid [`AtomTable`] configuration.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AtomTableConfigError {
    /// The requested capacity does not fit the immediate atom representation.
    CapacityTooLarge {
        /// Capacity supplied by the caller.
        requested: u32,
        /// Largest supported capacity.
        max: u32,
    },
}

impl std::fmt::Display for AtomTableConfigError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::CapacityTooLarge { requested, max } => {
                write!(
                    f,
                    "atom table capacity {requested} exceeds the maximum of {max}"
                )
            }
        }
    }
}

impl std::error::Error for AtomTableConfigError {}

/// Errors that can arise during atom-table operations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AtomTableError {
    /// The table is at its cap; the new atom cannot be created.
    ///
    /// OTP aborts the emulator when its atom table is full. DREAM reports the
    /// bound to its runtime caller, which can raise `system_limit` in the
    /// process that attempted the creation.
    CapExceeded {
        /// The configured cap that was reached.
        cap: u32,
    },
    /// The process-wide immediate-atom representation is full.
    ///
    /// Each VM applies its smaller configured cap first. This additional hard
    /// bound matters when many VMs in one Rust process create disjoint atoms:
    /// their immediate terms share one 24-bit registry. Dynamic construction
    /// returns this error instead of aborting the process.
    ProcessCapacityExceeded {
        /// The number of distinct immediate atom names the process can hold.
        capacity: usize,
    },
    /// The atom name exceeds the BEAM maximum of 255 characters.
    ///
    /// OTP's cap is `MAX_ATOM_CHARACTERS = 255` Unicode codepoints, not
    /// bytes; a multi-byte name can be far longer than 255 bytes and still
    /// be a valid atom. This variant surfaces that rejection separately from
    /// table-level resource exhaustion.
    NameTooLong {
        /// The codepoint count of the rejected name (same unit as `max`).
        len: usize,
        /// The maximum permitted length (255 codepoints per BEAM invariant).
        max: usize,
    },
}

impl std::fmt::Display for AtomTableError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::CapExceeded { cap } => {
                write!(f, "atom table cap exceeded ({cap} atoms)")
            }
            Self::ProcessCapacityExceeded { capacity } => {
                write!(f, "process atom capacity exceeded ({capacity} atoms)")
            }
            Self::NameTooLong { len, max } => {
                write!(f, "atom name too long ({len} characters; max {max})")
            }
        }
    }
}

impl std::error::Error for AtomTableError {}

// ---------------------------------------------------------------------------
// Internal types
// ---------------------------------------------------------------------------

/// Mutable per-shard state, held behind a `RwLock`.
struct ShardState {
    /// Names admitted by this VM and their process-wide packed identities.
    by_name: FxHashMap<Arc<str>, AtomIndex>,
}

impl ShardState {
    fn assert_gc_field_contract(&self) {
        let Self { by_name } = self;
        let _: &FxHashMap<Arc<str>, AtomIndex> = by_name;
    }

    fn new() -> Self {
        Self {
            by_name: FxHashMap::default(),
        }
    }
}

/// One shard of the atom table.
struct Shard {
    state: RwLock<ShardState>,
}

impl Shard {
    fn assert_gc_field_contract(&self) {
        let Self { state } = self;
        let _: &RwLock<ShardState> = state;
        let _: fn(&ShardState) = ShardState::assert_gc_field_contract;
    }

    fn new() -> Self {
        Self {
            state: RwLock::new(ShardState::new()),
        }
    }

    fn read(&self) -> RwLockReadGuard<'_, ShardState> {
        self.state.read().expect("atom-table shard lock poisoned")
    }

    fn write(&self) -> RwLockWriteGuard<'_, ShardState> {
        self.state.write().expect("atom-table shard lock poisoned")
    }
}

// ---------------------------------------------------------------------------
// AtomTable
// ---------------------------------------------------------------------------

/// One VM's admitted atom table.
///
/// All public methods take `&self`; interior mutability is via `RwLock`
/// on each shard. `AtomTable` is `Send + Sync` and safe for concurrent use
/// from multiple threads.
pub struct AtomTable {
    shards: Box<[Shard]>,
    /// The original VM's Atom account, if construction ran in a VM context.
    accounting: Option<AccountingContext>,
    /// Names in this VM's admission order.
    ///
    /// The process-global packed index is canonical representation, not this
    /// VM's table position. This inventory gives first admissions across
    /// different shards one VM-local linearization point without affecting
    /// existing-name lookup.
    admission_order: RwLock<Vec<Arc<str>>>,
    /// Maximum number of distinct atoms across all shards.
    cap: u32,
    /// Live atom count across all shards (approximate; updated atomically).
    total_count: AtomicU32,
    /// Lock-free fast-path slots populated once this VM admits common keyword atoms.
    cached_false: std::sync::OnceLock<AtomIndex>,
    cached_true: std::sync::OnceLock<AtomIndex>,
    cached_ok: std::sync::OnceLock<AtomIndex>,
    cached_error: std::sync::OnceLock<AtomIndex>,
    cached_undefined: std::sync::OnceLock<AtomIndex>,
    cached_timeout: std::sync::OnceLock<AtomIndex>,
}

impl AtomTable {
    /// Compile-time ownership contract for VM-global atom storage.
    #[doc(hidden)]
    pub fn assert_gc_field_contract(&self) {
        let Self {
            shards,
            accounting,
            admission_order,
            cap,
            total_count,
            cached_false,
            cached_true,
            cached_ok,
            cached_error,
            cached_undefined,
            cached_timeout,
        } = self;
        let _: *const Box<[Shard]> = shards;
        let _: &Option<AccountingContext> = accounting;
        let _: &RwLock<Vec<Arc<str>>> = admission_order;
        let _: &u32 = cap;
        let _: &AtomicU32 = total_count;
        let _: &std::sync::OnceLock<AtomIndex> = cached_false;
        let _: &std::sync::OnceLock<AtomIndex> = cached_true;
        let _: &std::sync::OnceLock<AtomIndex> = cached_ok;
        let _: &std::sync::OnceLock<AtomIndex> = cached_error;
        let _: &std::sync::OnceLock<AtomIndex> = cached_undefined;
        let _: &std::sync::OnceLock<AtomIndex> = cached_timeout;
        let _: fn(&Shard) = Shard::assert_gc_field_contract;
    }

    #[inline]
    fn fast_cached_slot(&self, name: &str) -> Option<&std::sync::OnceLock<AtomIndex>> {
        match name {
            "false" => Some(&self.cached_false),
            "true" => Some(&self.cached_true),
            "ok" => Some(&self.cached_ok),
            "error" => Some(&self.cached_error),
            "undefined" => Some(&self.cached_undefined),
            "timeout" => Some(&self.cached_timeout),
            _ => None,
        }
    }

    /// Borrow the admitted [`AtomIndex`] for `true` or `false` without locking
    /// or cloning when already interned in this VM.
    #[inline]
    pub fn existing_bool(&self, value: bool) -> Option<&AtomIndex> {
        if value {
            self.cached_true.get()
        } else {
            self.cached_false.get()
        }
    }

    /// Construct an atom table from a checked VM-level limit.
    #[must_use]
    pub fn with_limit(limit: AtomLimit) -> Self {
        Self::new(limit.get())
    }

    /// Constructs a new atom table with the given cap (max atom count).
    ///
    /// Use `AtomTable::default()` for the OTP-default cap (1,048,576).
    ///
    /// A zero capacity creates a closed table that accepts no new names.
    ///
    /// # Panics
    ///
    /// Panics when `capacity` exceeds [`MAX_CAPACITY`]. Use
    /// [`try_new`](Self::try_new) when the value comes from user configuration.
    pub fn new(capacity: u32) -> Self {
        Self::try_new(capacity).expect("atom table capacity fits the 24-bit representation")
    }

    /// Fallibly constructs an atom table with the requested capacity.
    ///
    /// # Errors
    ///
    /// Returns [`AtomTableConfigError::CapacityTooLarge`] when `capacity`
    /// exceeds the 24-bit index range ([`MAX_CAPACITY`]). Values up to and
    /// including [`MAX_CAPACITY`] are accepted, including zero.
    pub fn try_new(capacity: u32) -> Result<Self, AtomTableConfigError> {
        if capacity > MAX_CAPACITY {
            return Err(AtomTableConfigError::CapacityTooLarge {
                requested: capacity,
                max: MAX_CAPACITY,
            });
        }

        dreamvm_alloc::with_current_category(AllocationCategory::Atom, || {
            let accounting = dreamvm_alloc::capture_context();
            let shards: Box<[Shard]> = (0..SHARD_COUNT).map(|_| Shard::new()).collect();
            Ok(Self {
                shards,
                accounting,
                admission_order: RwLock::new(Vec::new()),
                cap: capacity,
                total_count: AtomicU32::new(0),
                cached_false: std::sync::OnceLock::new(),
                cached_true: std::sync::OnceLock::new(),
                cached_ok: std::sync::OnceLock::new(),
                cached_error: std::sync::OnceLock::new(),
                cached_undefined: std::sync::OnceLock::new(),
                cached_timeout: std::sync::OnceLock::new(),
            })
        })
    }

    /// Returns the canonical [`AtomIndex`] for `name`, interning it if absent.
    ///
    /// Repeated calls with the same `name` return the same [`AtomIndex`].
    /// The read path takes a shared shard lock and only escalates to a write
    /// lock on first intern, so existing-name lookup stays cheap under
    /// concurrency.
    ///
    /// # Errors
    ///
    /// - [`AtomTableError::NameTooLong`] if `name` exceeds 255 Unicode
    ///   codepoints, matching OTP's `MAX_ATOM_CHARACTERS`.
    /// - [`AtomTableError::CapExceeded`] if this VM's table is at its cap and
    ///   `name` has not been interned before.
    /// - [`AtomTableError::ProcessCapacityExceeded`] if the shared
    ///   process-wide registry that backs immediate atom terms is full.
    ///
    /// # Panics
    ///
    /// Panics if another thread panicked while publishing a first admission
    /// and poisoned the table's internal ordered-inventory lock.
    pub fn intern(&self, name: &str) -> Result<AtomIndex, AtomTableError> {
        let fast_slot = self.fast_cached_slot(name);
        if let Some(slot) = fast_slot
            && let Some(index) = slot.get()
        {
            return Ok(index.clone());
        }
        // Length guard before any table mutation. OTP caps atom names at 255
        // characters (MAX_ATOM_CHARACTERS in erts/emulator/beam/atom.h:29);
        // names beyond that are rejected with a typed error, never a panic.
        // `len` reports the codepoint count, the same unit as `max`, so the
        // error never mixes bytes against a character limit.
        let char_count = name.chars().count();
        if char_count > 255 {
            return Err(AtomTableError::NameTooLong {
                len: char_count,
                max: 255,
            });
        }

        let shard_id = shard_id_for(name);
        let shard = &self.shards[shard_id];

        // Fast path: read lock, atom already present.
        {
            let state = shard.read();
            if let Some(index) = state.by_name.get(name) {
                if let Some(slot) = fast_slot {
                    let _ = slot.set(index.clone());
                }
                return Ok(index.clone());
            }
        }

        // Slow path: write lock, insert new atom.
        let mut state = shard.write();

        // Re-check after acquiring the write lock. Capacity is claimed only
        // after this check, so concurrent first interns of the same name wait
        // for the winner instead of observing its in-flight slot as a full
        // table.
        if let Some(index) = state.by_name.get(name) {
            if let Some(slot) = fast_slot {
                let _ = slot.set(index.clone());
            }
            return Ok(index.clone());
        }

        // Claim one VM-local capacity slot. The CAS prevents different shards
        // from overshooting the table cap concurrently.
        loop {
            let current = self.total_count.load(Ordering::Acquire);
            if current >= self.cap {
                return Err(AtomTableError::CapExceeded { cap: self.cap });
            }
            if self
                .total_count
                .compare_exchange(current, current + 1, Ordering::AcqRel, Ordering::Relaxed)
                .is_ok()
            {
                break;
            }
        }

        // Reserve the process-wide immediate-term identity before publishing
        // the VM-local entry. `Term::atom_indexed` can then only find an
        // existing identity and cannot turn aggregate multi-VM exhaustion into
        // a process-wide panic. Nothing in the VM table has been mutated yet;
        // on failure, release the count slot claimed above.
        // A newly created canonical entry keeps this first admitting VM's
        // original Atom allocation origin even when another VM later imports
        // its identity. Existing registry backing is not recharged.
        self.with_atom_scope(|| {
            let index = match atom_registry::try_intern(name) {
                Ok(index) => index,
                Err(error) => {
                    self.total_count.fetch_sub(1, Ordering::Relaxed);
                    return Err(match error {
                        AtomRegistryError::CapacityExceeded { capacity } => {
                            AtomTableError::ProcessCapacityExceeded { capacity }
                        }
                        AtomRegistryError::InvalidName(_) => AtomTableError::NameTooLong {
                            len: name.chars().count(),
                            max: 255,
                        },
                    });
                }
            };
            // The ordered inventory is also the cross-shard linearization point
            // for a successful first admission. Keep its write guard until the
            // shard entry is published, so `names()` cannot observe the inventory
            // entry before the corresponding lookup entry exists. This lock is
            // never taken by existing-name lookups.
            let admitted_name: Arc<str> = Arc::from(name);
            let mut admission_order = self
                .admission_order
                .write()
                .expect("atom-table admission-order lock poisoned");
            admission_order.push(Arc::clone(&admitted_name));
            state.by_name.insert(admitted_name, index.clone());
            if let Some(slot) = fast_slot {
                let _ = slot.set(index.clone());
            }
            Ok(index)
        })
    }

    /// The existence predicate behind `list_to_existing_atom/1` and
    /// `binary_to_existing_atom/{1,2}` (OTP's `erts_atom_get`).
    ///
    /// Returns the [`AtomIndex`] for `name` if it was previously interned
    /// into this table, `None` otherwise. This method is read-only: it never
    /// inserts, so an absent name stays absent, unlike
    /// [`intern`](Self::intern) which creates on miss.
    ///
    /// A name longer than 255 codepoints could never have been interned, so
    /// it returns `None` without hashing the string, matching OTP's early-out
    /// in `list_to_existing_atom/1`.
    pub fn existing(&self, name: &str) -> Option<AtomIndex> {
        if let Some(slot) = self.fast_cached_slot(name)
            && let Some(index) = slot.get()
        {
            return Some(index.clone());
        }
        // An over-length name cannot have been interned (intern rejects it),
        // so skip the hash and report absent directly. Matches OTP's order:
        // the length is implied by the buffer the BIF built before calling
        // erts_atom_get.
        if name.chars().count() > 255 {
            return None;
        }
        self.by_name(name)
    }

    /// Check whether `name` is already present without cloning its identity.
    ///
    /// This is the boolean counterpart to [`existing`](Self::existing) for
    /// callers that do not need the admitted [`AtomIndex`]. It preserves the
    /// same 255-codepoint early return and VM-local shard lookup, and never
    /// inserts a missing name.
    pub fn contains_existing(&self, name: &str) -> bool {
        if let Some(slot) = self.fast_cached_slot(name)
            && slot.get().is_some()
        {
            return true;
        }
        if name.chars().count() > 255 {
            return false;
        }
        let shard_id = shard_id_for(name);
        self.shards[shard_id].read().by_name.contains_key(name)
    }

    /// Borrow the cached `true` atom index if already admitted in this VM.
    #[doc(hidden)]
    #[must_use]
    #[inline]
    pub fn cached_true(&self) -> Option<&AtomIndex> {
        self.cached_true.get()
    }

    /// Borrow the cached `false` atom index if already admitted in this VM.
    #[doc(hidden)]
    #[must_use]
    #[inline]
    pub fn cached_false(&self) -> Option<&AtomIndex> {
        self.cached_false.get()
    }

    /// Borrow the cached `undefined` atom index if already admitted in this VM.
    #[doc(hidden)]
    #[must_use]
    #[inline]
    pub fn cached_undefined(&self) -> Option<&AtomIndex> {
        self.cached_undefined.get()
    }

    /// Latin-1 existence predicate -- the [`existing`](Self::existing)
    /// counterpart to [`intern_latin1`](Self::intern_latin1).
    ///
    /// Decodes `bytes` as Latin-1 to the SAME canonical UTF-8 form
    /// `intern_latin1` would store, then looks the name up read-only. So a
    /// Latin-1-encoded `binary_to_existing_atom(<<C/utf8>>, latin1)` finds the
    /// UTF-8-canonical atom that an earlier `intern`/`intern_latin1` stored,
    /// matching OTP, where both encodings resolve to one table entry.
    ///
    /// Returns `None` for an over-length name (mirroring `existing`) and for a
    /// name that was never interned. Never inserts.
    pub fn existing_latin1(&self, bytes: &[u8]) -> Option<AtomIndex> {
        let name = decode_latin1(bytes)?;
        self.existing(name.as_str())
    }

    /// Looks up the `AtomIndex` for an existing atom name.
    ///
    /// Returns `None` if the atom has not been interned.
    pub fn by_name(&self, name: &str) -> Option<AtomIndex> {
        if let Some(slot) = self.fast_cached_slot(name)
            && let Some(index) = slot.get()
        {
            return Some(index.clone());
        }
        let shard_id = shard_id_for(name);
        let state = self.shards[shard_id].read();
        state.by_name.get(name).cloned()
    }

    /// Returns the name for a given `AtomIndex`.
    ///
    /// Returns a cloned `Arc<str>` (one atomic refcount bump, no string
    /// allocation). Returns `None` when the identity was not admitted by this
    /// table or its packed index does not match the process registry. The
    /// latter check prevents an index produced by another registry or test
    /// helper from resolving to an unrelated local atom.
    pub fn by_index(&self, idx: AtomIndex) -> Option<Arc<str>> {
        self.admitted_name_at(idx.atom().as_str(), idx.index(), idx.generation())
    }

    /// Returns the admitted name for a process-wide raw atom index.
    ///
    /// Used by `erlang:list_to_ref/1` and `erlang:list_to_port/1` when parsing
    /// the numeric channel slot in `"#Ref<N.X.Y.Z>"` form. The channel number
    /// is a raw atom-table index (OTP's `atomval` /
    /// `erts_channel_no_to_dist_entry` convention); the generation field of an
    /// [`AtomIndex`] is not checked here because atoms are append-only and the
    /// caller obtained `N` from a string rather than a live term.
    ///
    /// Returns `None` if `raw` is unassigned process-wide or its atom was not
    /// admitted by this VM.
    pub fn by_raw_index(&self, raw: u32) -> Option<Arc<str>> {
        let entry = atom_registry::resolve(raw)?;
        self.admitted_name_at(entry.name(), raw, 0)
    }

    /// Returns OTP's `ord0` key for an atom admitted by this table.
    ///
    /// `ord0` holds the first up-to-4 bytes of the atom name packed as a big-
    /// endian `u32`, enabling fast lexicographic comparison without a full
    /// string compare (BEAM's ord0-then-memcmp ordering). Returns `None` for an
    /// identity that this VM did not admit or whose packed index is invalid.
    pub fn ord0(&self, idx: AtomIndex) -> Option<u32> {
        self.admitted_name_at(idx.atom().as_str(), idx.index(), idx.generation())?;
        atom_registry::global().ord0(idx.index())
    }

    /// Decodes `bytes` as Latin-1 (ISO 8859-1) and interns the resulting name.
    ///
    /// For names that fit in 7-bit ASCII this returns the same [`AtomIndex`]
    /// as [`intern`](Self::intern); for bytes `0x80..=0xFF` the canonical
    /// two-byte UTF-8 form is stored, matching OTP's Latin-1 atom handling.
    ///
    /// # Errors
    ///
    /// - [`AtomTableError::NameTooLong`] if the decoded name exceeds 255
    ///   codepoints (one byte is one codepoint under Latin-1).
    /// - [`AtomTableError::CapExceeded`] if this VM's table is at its cap and
    ///   the decoded name is new.
    /// - [`AtomTableError::ProcessCapacityExceeded`] if the shared
    ///   process-wide registry is full.
    pub fn intern_latin1(&self, bytes: &[u8]) -> Result<AtomIndex, AtomTableError> {
        // `decode_latin1` handles the Latin-1 -> UTF-8 decoding and the
        // 255-character cap validation; for over-length input it yields the
        // `NameTooLong` error (intern's own guard would catch it too, but the
        // dedicated error carries the byte-accurate codepoint count). The
        // decode is factored out so `existing_latin1` can reuse it WITHOUT
        // inserting -- a strict existence check must never mint the atom.
        let name = decode_latin1(bytes).ok_or(AtomTableError::NameTooLong {
            len: bytes.len(),
            max: 255,
        })?;
        self.intern(name.as_str())
    }

    /// Returns every name this VM has admitted, in this table's admission
    /// order.
    ///
    /// The process-wide registry assigns canonical packed identities across
    /// every VM in the process, so sorting those identities would let a
    /// sibling VM perturb this table's observable order. The ordered inventory
    /// is VM-owned and records only successful first admissions. Crash-dump
    /// capture is the caller
    /// (`erl_crash_dump.c`'s `dump_atoms` writes the same set, one name per
    /// line), so the cost of collecting the whole table is paid once, at the
    /// point the VM is already going down.
    ///
    /// Each name is an `Arc<str>` clone: one refcount bump, no string copy.
    ///
    /// # Panics
    ///
    /// Panics if another thread panicked while publishing a first admission
    /// and poisoned the table's internal ordered-inventory lock.
    pub fn names(&self) -> Vec<Arc<str>> {
        self.admission_order
            .read()
            .expect("atom-table admission-order lock poisoned")
            .clone()
    }

    /// Returns the current atom count across all shards.
    ///
    /// The count is maintained atomically. A concurrent insertion claims its
    /// capacity slot before publishing the entry, so a reader may briefly
    /// observe that in-flight claim.
    pub fn len(&self) -> u32 {
        self.total_count.load(Ordering::Relaxed)
    }

    /// Returns `true` if no atoms have been interned.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Returns the maximum number of distinct atoms this VM can admit.
    pub fn capacity(&self) -> u32 {
        self.cap
    }

    fn with_atom_scope<R>(&self, f: impl FnOnce() -> R) -> R {
        match &self.accounting {
            Some(context) => context.with_scope(f),
            None => dreamvm_alloc::with_current_category(AllocationCategory::Atom, f),
        }
    }

    fn admitted_name_at(&self, name: &str, index: u32, generation: u16) -> Option<Arc<str>> {
        let state = self.shards[shard_id_for(name)].read();
        let (stored_name, stored_index) = state.by_name.get_key_value(name)?;
        (stored_index.index() == index && stored_index.generation() == generation)
            .then(|| Arc::clone(stored_name))
    }
}

impl Default for AtomTable {
    fn default() -> Self {
        Self::new(DEFAULT_CAPACITY)
    }
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Decode Latin-1 (ISO 8859-1) bytes to the canonical UTF-8 atom name.
///
/// Returns `None` when the name exceeds OTP's 255-character cap (for Latin-1
/// each byte is exactly one codepoint, so `bytes.len()` is the codepoint
/// count). Delegates to `erly_symbols::Atom::from_latin1` so the decode and
/// the cap check stay identical to the canonical interning path. Callers borrow
/// the decoded name for admission or a read-only lookup without copying it.
/// The only `from_latin1` error is `TooLong`, which maps to `None` here.
fn decode_latin1(bytes: &[u8]) -> Option<Atom> {
    Atom::from_latin1(bytes).ok()
}

/// Compute the shard id for a name using FxHash.
///
/// Shard selection: `hash(name) & 0xF` (16 shards via mask; power-of-two
/// for cheap modulo). A fast non-crypto hash is correct here: only 4 bits of
/// distribution are needed, and shard selection is not a DoS surface (the
/// `by_name` map is the index of record; a shard collision just routes two
/// names to the same shard and costs one extra RwLock, not a correctness or
/// quality issue). Using a crypto hasher here previously cost a full SipHash
/// per intern solely to choose 4 bits.
fn shard_id_for(name: &str) -> usize {
    let mut h = FxHasher::default();
    name.hash(&mut h);
    (h.finish() & SHARD_MASK) as usize
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    // -----------------------------------------------------------------------
    // Constructed-input tests
    // -----------------------------------------------------------------------

    #[test]
    fn intern_same_name_twice_returns_equal_index() {
        let table = AtomTable::default();
        let a = table.intern("foo").unwrap();
        let b = table.intern("foo").unwrap();
        // AtomIndex equality is on the canonical Atom, not packed bits.
        assert_eq!(a, b, "same name must produce equal AtomIndex");
    }

    #[test]
    fn intern_reserves_the_process_wide_term_identity() {
        let table = AtomTable::default();
        let local = table.intern("vm_owned_dynamic_atom").unwrap();
        let immediate = atom_registry::try_intern("vm_owned_dynamic_atom").unwrap();

        assert_eq!(local.atom(), immediate.atom());
        assert_eq!(local.as_packed(), immediate.as_packed());
        let owner = dreamvm_term::OwnedTerm::portable_atom(local.atom().clone());
        assert_eq!(
            owner.as_portable_atom().unwrap().as_str(),
            "vm_owned_dynamic_atom"
        );
    }

    #[test]
    fn intern_different_names_returns_different_indices() {
        let table = AtomTable::default();
        let a = table.intern("foo").unwrap();
        let b = table.intern("bar").unwrap();
        assert_ne!(a, b, "different names must produce different AtomIndex");
        // Packed indices must also differ.
        assert_ne!(a.index(), b.index());
    }

    #[test]
    fn by_name_returns_same_index_as_intern() {
        let table = AtomTable::default();
        let interned = table.intern("hello").unwrap();
        let looked_up = table
            .by_name("hello")
            .expect("must be present after intern");
        assert_eq!(interned, looked_up);
        // Packed bits must agree too.
        assert_eq!(interned.index(), looked_up.index());
        assert_eq!(interned.generation(), looked_up.generation());
    }

    #[test]
    fn by_name_returns_none_for_absent_atom() {
        let table = AtomTable::default();
        assert!(table.by_name("not_there").is_none());
    }

    #[test]
    fn by_index_returns_name_for_freshly_interned_atom() {
        let table = AtomTable::default();
        let idx = table.intern("world").unwrap();
        let name = table.by_index(idx).expect("must be present after intern");
        assert_eq!(name.as_ref(), "world");
    }

    #[test]
    fn by_index_rejects_a_forged_packed_identity() {
        let table = AtomTable::default();
        let idx = table.intern("transient").unwrap();
        let forged = AtomIndex::pack(idx.atom().clone(), idx.index(), 1);

        assert!(
            table.by_index(forged).is_none(),
            "the table must reject a non-canonical generation"
        );
    }

    #[test]
    fn vm_tables_share_the_process_wide_dense_index() {
        let first = AtomTable::default();
        let second = AtomTable::default();

        let first_index = first.intern("shared_between_vms").unwrap();
        let second_index = second.intern("shared_between_vms").unwrap();

        assert_eq!(first_index.index(), second_index.index());
        assert_eq!(
            second.by_raw_index(first_index.index()).as_deref(),
            Some("shared_between_vms")
        );
    }

    #[test]
    fn raw_lookup_requires_admission_by_this_vm() {
        let first = AtomTable::default();
        let second = AtomTable::default();
        let index = first.intern("first_vm_only").unwrap();

        assert!(second.by_index(index.clone()).is_none());
        assert!(second.by_raw_index(index.index()).is_none());
    }

    #[test]
    fn atom_limit_accepts_only_the_vm_configuration_domain() {
        assert_eq!(
            AtomLimit::new(AtomLimit::MIN)
                .expect("minimum atom limit")
                .get(),
            AtomLimit::MIN
        );
        assert_eq!(AtomLimit::default(), AtomLimit::DEFAULT);
        assert_eq!(AtomLimit::DEFAULT.get(), DEFAULT_CAPACITY);
        assert_eq!(
            AtomLimit::new(AtomLimit::MAX)
                .expect("maximum atom limit")
                .get(),
            AtomLimit::MAX
        );
        assert_eq!(
            AtomLimit::new(AtomLimit::MIN - 1)
                .expect_err("below-minimum atom limit")
                .limit(),
            AtomLimit::MIN - 1
        );
        assert_eq!(
            AtomLimit::new(AtomLimit::MAX + 1)
                .expect_err("above-maximum atom limit")
                .limit(),
            AtomLimit::MAX + 1
        );
    }

    #[test]
    fn checked_limit_constructs_a_table_with_the_same_capacity() {
        let limit = AtomLimit::new(32_768).expect("supported atom limit");
        assert_eq!(AtomTable::with_limit(limit).capacity(), limit.get());
    }

    #[test]
    fn cap_exceeded_when_table_is_full() {
        let cap = 3u32;
        let table = AtomTable::new(cap);

        // Fill the table to cap.
        table.intern("a").unwrap();
        table.intern("b").unwrap();
        table.intern("c").unwrap();

        // One more new atom must fail.
        let result = table.intern("d");
        assert!(
            matches!(result, Err(AtomTableError::CapExceeded { cap: 3 })),
            "expected CapExceeded(3), got {result:?}"
        );
    }

    #[test]
    fn zero_capacity_is_a_valid_closed_table() {
        let table = AtomTable::new(0);

        assert_eq!(table.capacity(), 0);
        assert_eq!(
            table.intern("closed_table_atom"),
            Err(AtomTableError::CapExceeded { cap: 0 })
        );
    }

    #[test]
    fn invalid_capacity_is_not_silently_clamped() {
        assert!(matches!(
            AtomTable::try_new(MAX_CAPACITY + 1),
            Err(AtomTableConfigError::CapacityTooLarge {
                requested,
                max: MAX_CAPACITY,
            }) if requested == MAX_CAPACITY + 1
        ));
    }

    #[test]
    fn interning_existing_atom_at_cap_succeeds() {
        let table = AtomTable::new(1);
        table.intern("only").unwrap();
        assert!(table.contains_existing("only"));
        assert!(!table.contains_existing("not_admitted"));
        assert_eq!(table.len(), 1);

        // Re-intern of the same name must succeed even though we're at cap.
        let result = table.intern("only");
        assert!(
            result.is_ok(),
            "re-intern of existing atom must succeed at cap"
        );
    }

    #[test]
    fn concurrent_first_intern_of_one_name_succeeds_at_cap() {
        use std::sync::{Arc, Barrier};
        use std::thread;

        let thread_count = 16;
        let table = Arc::new(AtomTable::new(1));
        let barrier = Arc::new(Barrier::new(thread_count));
        let handles: Vec<_> = (0..thread_count)
            .map(|_| {
                let table = Arc::clone(&table);
                let barrier = Arc::clone(&barrier);
                thread::spawn(move || {
                    barrier.wait();
                    table.intern("one_shared_name")
                })
            })
            .collect();

        let indices: Vec<_> = handles
            .into_iter()
            .map(|handle| handle.join().expect("intern thread must not panic"))
            .collect::<Result<_, _>>()
            .expect("duplicate admission must not spuriously hit the cap");

        assert_eq!(table.len(), 1);
        assert!(indices.windows(2).all(|pair| pair[0] == pair[1]));
    }

    #[test]
    fn concurrent_distinct_interns_do_not_exceed_the_limit() {
        use std::sync::Arc;
        use std::thread;

        let table = Arc::new(AtomTable::new(8));
        let handles: Vec<_> = (0..64)
            .map(|number| {
                let table = Arc::clone(&table);
                thread::spawn(move || table.intern(&format!("limited_atom_{number}")))
            })
            .collect();
        let admitted = handles
            .into_iter()
            .map(|handle| handle.join().expect("intern thread must not panic"))
            .filter(Result::is_ok)
            .count();

        assert_eq!(admitted, 8);
        assert_eq!(table.len(), 8);
    }

    #[test]
    fn latin1_intern_matches_utf8_intern_for_ascii() {
        let table = AtomTable::default();
        let via_utf8 = table.intern("hello").unwrap();
        let via_latin1 = table.intern_latin1(b"hello").unwrap();
        assert_eq!(
            via_utf8, via_latin1,
            "latin-1 ASCII path must return same AtomIndex as UTF-8 path"
        );
    }

    #[test]
    fn latin1_intern_e_acute_matches_utf8_unicode_escape() {
        // 0xE9 is Latin-1 'e with acute' (U+00E9).
        // intern_latin1(b"\xe9") should equal intern("\u{00e9}").
        let table = AtomTable::default();
        let via_utf8 = table.intern("\u{00e9}").unwrap();
        let via_latin1 = table.intern_latin1(&[0xe9u8]).unwrap();
        assert_eq!(
            via_utf8, via_latin1,
            "latin-1 0xE9 must intern to the same slot as UTF-8 U+00E9"
        );
    }

    #[test]
    fn intern_latin1_too_long_returns_name_too_long_error() {
        // 256 bytes: one over the OTP 255-byte atom cap.
        let too_long = vec![b'a'; 256];
        let table = AtomTable::default();
        let result = table.intern_latin1(&too_long);
        assert!(
            matches!(
                result,
                Err(AtomTableError::NameTooLong { len: 256, max: 255 })
            ),
            "expected NameTooLong(256, 255), got {result:?}"
        );
    }

    // -----------------------------------------------------------------------
    // existing / existing_latin1 -- the erts_atom_get predicate
    // (list_to_existing_atom / binary_to_existing_atom)
    // -----------------------------------------------------------------------

    #[test]
    fn existing_returns_none_before_intern_and_some_after() {
        let table = AtomTable::default();
        assert!(!table.contains_existing("not_yet_seen"));
        assert!(
            table.existing("not_yet_seen").is_none(),
            "existing must report absent for a never-interned name"
        );
        let interned = table.intern("not_yet_seen").unwrap();
        assert!(table.contains_existing("not_yet_seen"));
        let found = table
            .existing("not_yet_seen")
            .expect("existing must find the name once interned");
        assert_eq!(interned, found, "existing must return the interned index");
    }

    #[test]
    fn existing_never_inserts() {
        // A failed existence check must not mint the atom: a subsequent
        // `existing` is still absent, and the table count stays at zero.
        let table = AtomTable::default();
        assert!(!table.contains_existing("ghost"));
        assert!(table.existing("ghost").is_none());
        assert!(!table.contains_existing("ghost"));
        assert!(
            table.existing("ghost").is_none(),
            "existing must be read-only -- a prior call must not have inserted"
        );
        assert_eq!(table.len(), 0, "existing must not grow the table");
    }

    #[test]
    fn existing_over_255_returns_none_without_hashing() {
        // 256 chars: one over the cap. Such a name could never have been
        // interned, so `existing` reports absent (the early-out path).
        let table = AtomTable::default();
        let too_long = "a".repeat(256);
        assert!(!table.contains_existing(&too_long));
        assert!(
            table.existing(&too_long).is_none(),
            "existing must report absent for an over-length name"
        );
    }

    #[test]
    fn existing_latin1_finds_utf8_canonical_atom() {
        // Intern via the UTF-8 path, then look it up via the Latin-1
        // existence predicate: both encodings must resolve to one entry.
        // 0xE9 is Latin-1 'e with acute' (U+00E9).
        let table = AtomTable::default();
        let interned = table.intern("\u{00e9}").unwrap();
        let found = table
            .existing_latin1(&[0xe9u8])
            .expect("existing_latin1 must find the UTF-8-canonical atom");
        assert_eq!(
            interned, found,
            "latin-1 existence lookup must agree with the UTF-8 intern"
        );
    }

    #[test]
    fn existing_latin1_absent_returns_none() {
        let table = AtomTable::default();
        assert!(
            table.existing_latin1(b"never_interned").is_none(),
            "existing_latin1 must report absent for an unseen name"
        );
    }

    #[test]
    fn existing_latin1_over_255_returns_none() {
        // 256 latin-1 bytes = 256 codepoints, one over the cap.
        let table = AtomTable::default();
        let too_long = vec![b'a'; 256];
        assert!(
            table.existing_latin1(&too_long).is_none(),
            "existing_latin1 must report absent for an over-length name"
        );
    }

    #[test]
    fn intern_utf8_too_long_returns_name_too_long_error() {
        // 256 single-byte chars: one over the OTP 255-character atom cap.
        // The UTF-8 intern path must return NameTooLong, never panic.
        let too_long: String = "a".repeat(256);
        let table = AtomTable::default();
        let result = table.intern(&too_long);
        assert!(
            matches!(
                result,
                Err(AtomTableError::NameTooLong { len: 256, max: 255 })
            ),
            "expected NameTooLong(256, 255), got {result:?}"
        );
    }

    #[test]
    fn name_too_long_reports_codepoint_count_not_byte_length() {
        // OTP's cap is MAX_ATOM_CHARACTERS = 255 *characters*, not bytes
        // (erts/emulator/beam/atom.h:29). A 256-codepoint atom built from a
        // 2-byte UTF-8 character is 512 bytes long. The rejection must report
        // the codepoint count (256) against the codepoint limit (255), so the
        // `len` and `max` fields share the same unit. Reporting `name.len()`
        // (512 bytes) against a 255 limit mixes units and lies about why the
        // atom was rejected.
        let too_long: String = "\u{00e9}".repeat(256); // 256 chars, 512 bytes
        assert_eq!(too_long.chars().count(), 256);
        assert_eq!(too_long.len(), 512);
        let table = AtomTable::default();
        let result = table.intern(&too_long);
        assert!(
            matches!(
                result,
                Err(AtomTableError::NameTooLong { len: 256, max: 255 })
            ),
            "expected NameTooLong(len: 256 codepoints, max: 255), got {result:?}"
        );
    }

    #[test]
    fn ord0_uses_otp_staggered_shift_formula() {
        let table = AtomTable::default();
        let idx = table.intern("abcd").unwrap();
        // OTP packs "abcd" (0x61,0x62,0x63,0x64) as
        // (0x61<<23) + (0x62<<15) + (0x63<<7) + (0x64>>1) = 0x30B131B2.
        // Verified against erts/emulator/beam/atom.c:173-184. A plain
        // big-endian pack (0x61626364) would be wrong and would sort atoms
        // differently from C BEAM once the ord0 fast-path activates at v0.2+.
        let expected = (u32::from(b'a') << 23)
            + (u32::from(b'b') << 15)
            + (u32::from(b'c') << 7)
            + (u32::from(b'd') >> 1);
        assert_eq!(expected, 0x30B1_31B2, "OTP ord0 formula for \"abcd\"");
        assert_eq!(table.ord0(idx).unwrap(), expected);
    }

    #[test]
    fn ord0_byte3_lands_in_low_seven_bits() {
        // OTP's formula shifts byte 3 right by one, so the last byte's high bit
        // is dropped and it occupies only the low 7 bits. This regression test
        // pins that staggered layout: "abca" and "abcb" differ only in byte 3,
        // and the difference must be exactly (b - a) >> 1 in the low bits, not a
        // full-byte difference as a naive big-endian pack would produce.
        let table = AtomTable::default();
        let a = table.ord0(table.intern("abca").unwrap()).unwrap();
        let b = table.ord0(table.intern("abcb").unwrap()).unwrap();
        assert_eq!(b - a, (u32::from(b'b') >> 1) - (u32::from(b'a') >> 1));
    }

    #[test]
    fn ord0_short_name_zero_pads_missing_bytes() {
        // Names shorter than 4 bytes pad the missing positions with 0, matching
        // OTP's `for(; i < 4; ++i) c[i] = '\0';` loop.
        let table = AtomTable::default();
        let idx = table.intern("ab").unwrap();
        let expected = (u32::from(b'a') << 23) + (u32::from(b'b') << 15);
        assert_eq!(table.ord0(idx).unwrap(), expected);
    }

    #[test]
    fn ord0_returns_none_for_forged_generation() {
        let table = AtomTable::default();
        let idx = table.intern("ord0_atom").unwrap();
        let forged = AtomIndex::pack(idx.atom().clone(), idx.index(), 1);
        assert!(
            table.ord0(forged).is_none(),
            "a forged generation must return None from ord0"
        );
    }

    #[test]
    fn len_tracks_live_atom_count() {
        let table = AtomTable::default();
        assert_eq!(table.len(), 0);
        assert!(table.is_empty());

        table.intern("a").unwrap();
        assert_eq!(table.len(), 1);

        table.intern("a").unwrap(); // idempotent
        assert_eq!(table.len(), 1);

        table.intern("b").unwrap();
        assert_eq!(table.len(), 2);
    }

    /// `names` reports every admitted name once, in admission order, and
    /// reports only what this table admitted.
    #[test]
    fn names_lists_this_vms_atoms_in_admission_order() {
        let table = AtomTable::default();
        assert!(table.names().is_empty());

        // Interleave shards: `zebra`, `a`, and `mm` hash to different shards,
        // so a per-shard walk cannot recover admission order.
        for name in ["zebra", "a", "mm", "a"] {
            table.intern(name).unwrap();
        }

        let names: Vec<String> = table.names().iter().map(|n| n.to_string()).collect();
        assert_eq!(names, vec!["zebra", "a", "mm"]);
        assert_eq!(names.len(), table.len() as usize);

        // A sibling VM's atoms do not appear here even though the index space
        // is process-wide.
        let other = AtomTable::default();
        other.intern("only_in_other").unwrap();
        assert!(!table.names().iter().any(|n| &**n == "only_in_other"));
    }

    #[test]
    fn names_uses_this_vms_admission_order_after_a_sibling_preintern() {
        let sibling = AtomTable::default();
        let table = AtomTable::default();
        let second = "vm_local_admission_second_preinterned_by_sibling_v1";
        let first = "vm_local_admission_first_after_sibling_v1";

        // Give `second` the lower process-global packed index without
        // admitting it to `table` yet. That shared representation detail must
        // not reorder this VM's own table snapshot.
        let sibling_identity = sibling.intern(second).unwrap();
        table.intern(first).unwrap();
        let local_identity = table.intern(second).unwrap();

        assert_eq!(local_identity, sibling_identity);
        assert_eq!(local_identity.as_packed(), sibling_identity.as_packed());

        let snapshot = table.names();
        let names: Vec<&str> = snapshot.iter().map(AsRef::as_ref).collect();
        assert_eq!(names, vec![first, second]);
    }

    // -----------------------------------------------------------------------
    // Concurrent correctness test
    // -----------------------------------------------------------------------

    #[test]
    fn concurrent_interns_return_consistent_indices() {
        use std::sync::Arc;
        use std::thread;

        let table = Arc::new(AtomTable::default());
        let thread_count = 8usize;
        let atoms_per_thread = 50usize;

        let handles: Vec<_> = (0..thread_count)
            .map(|_t| {
                let table = Arc::clone(&table);
                thread::spawn(move || {
                    (0..atoms_per_thread)
                        .map(|i| {
                            let name = format!("atom_{}", i % 20); // 20 distinct names
                            let idx = table.intern(&name).unwrap();
                            (name, idx)
                        })
                        .collect::<Vec<_>>()
                })
            })
            .collect();

        let results: Vec<_> = handles.into_iter().map(|h| h.join().unwrap()).collect();

        // All threads must agree on the AtomIndex for any given name.
        let mut canonical: FxHashMap<String, AtomIndex> = FxHashMap::default();
        for thread_results in &results {
            for (name, idx) in thread_results {
                let entry = canonical.entry(name.clone()).or_insert_with(|| idx.clone());
                assert_eq!(
                    entry, idx,
                    "concurrent interns of {name:?} must return the same AtomIndex"
                );
            }
        }

        let first_snapshot = table.names();
        let second_snapshot = table.names();
        assert_eq!(first_snapshot, second_snapshot);
        assert_eq!(first_snapshot.len(), canonical.len());
        for name in canonical.keys() {
            assert_eq!(
                first_snapshot
                    .iter()
                    .filter(|entry| entry.as_ref() == name.as_str())
                    .count(),
                1,
                "the shared table inventory records {name:?} exactly once"
            );
        }
    }

    // -----------------------------------------------------------------------
    // Round-trip property tests
    // -----------------------------------------------------------------------

    proptest::proptest! {
        #[test]
        fn intern_then_lookup_returns_original_name(name in proptest::string::string_regex("[a-z][a-z0-9_]{0,30}").unwrap()) {
            let table = AtomTable::default();
            let idx = table.intern(&name).unwrap();
            // by_index returns the original name.
            let retrieved_name = table.by_index(idx.clone()).unwrap();
            assert_eq!(retrieved_name.as_ref(), name.as_str());
            // by_name on that retrieved name returns an equal AtomIndex.
            let retrieved_idx = table.by_name(&retrieved_name).unwrap();
            assert_eq!(idx, retrieved_idx);
        }

        #[test]
        fn intern_twice_returns_same_index(name in proptest::string::string_regex("[a-z][a-z0-9_]{0,20}").unwrap()) {
            let table = AtomTable::default();
            let a = table.intern(&name).unwrap();
            let b = table.intern(&name).unwrap();
            assert_eq!(a, b);
            assert_eq!(a.index(), b.index());
            assert_eq!(a.generation(), b.generation());
        }
    }
}
