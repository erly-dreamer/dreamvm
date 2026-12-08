//! Four-mode `SPACE_DETACHED` ETS registry, table lifecycle, and BIF surface
//! built directly on `dreamvm-core-heap::ets_full` and `dreamvm-core-bif`.
//!
//! Zero `OwnedTerm` or `TermDocument` intermediate staging is used: table objects,
//! heir/gift terms, compiled match specifications, and continuations live in
//! `SPACE_DETACHED` `DetachedRow` slabs accounted under `OriginAlloc<Ets>`.

use core::sync::atomic::{
    AtomicBool, AtomicU8, AtomicU32, AtomicU64, AtomicUsize, Ordering as AtomicOrdering,
};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Arc, LazyLock, Mutex, RwLock, Weak};

use dreamvm_core_bif::yielding::{CoreYieldStep, CoreYieldingBif, yield_core_bif};
use dreamvm_core_bif::{BIF_RAW, BifCtx, BifErr, BifRet, BifVal, CoreBifEntry, CoreBifEnv};
use dreamvm_core_heap::bigint::from_u64;
use dreamvm_core_heap::cold_resources::{
    ColdResourceTable, SharedColdResourceTable, alloc_cold_handle_in_heap, read_cold_handle_in_heap,
};
use dreamvm_core_heap::compare::beam_eq_exact_in_heap;
use dreamvm_core_heap::ets::ETS_TID_REF_FLAG;
use dreamvm_core_heap::ets_full::{
    CounterOp, DeferredRetirement, DetachedRow, EtsTable, EtsTableOptions, EtsTableType,
    EtsWriteConcurrency, WalkFrom, cmp_partly_bound, is_ms_wildcard, ms_has_map, ms_is_fully_bound,
    partly_bound_can_match, term_eq_exact_cross,
};
use dreamvm_core_heap::match_spec::{CompiledMatchSpec, LocalProcess};
use dreamvm_core_heap::origin_alloc::{AllocCategory, Ets};
use dreamvm_core_heap::region::{HeapErr, HeapMut};
use dreamvm_core_heap::{OriginAlloc, ProcWordVec};
use dreamvm_core_word::{
    ATOM_FALSE, ATOM_OK, ATOM_TRUE, ATOM_UNDEFINED, AtomTable, EMPTY_TUPLE_RAW, HDR_SUBTAG_MASK,
    HDR_TUPLE, RawWord, SPACE_LITERAL, TAG_BOXED, TAG_CONS, TAG_MASK, TAG_TUPLE,
};

pub use crate::types::{
    AccessMode, TableId, TableType, WriteConcurrency, effective_write_concurrency,
};
use crate::types::{MAX_EXPLICIT_LOCKS, reduce_explicit_locks};

/// Reserved `HDR_LOCAL_REF` bit marking an `ets:internal_request_all/0` reply tag reference.
pub const ETS_REQ_REF_FLAG: u64 = 1_u64 << 59;

const ETS_REF_KIND_MASK: u64 = ETS_TID_REF_FLAG | ETS_REQ_REF_FLAG;
const ETS_REF_ID_MASK: u64 = (1_u64 << 59) - 1;

/// Default initial named-table index sizing hint (`+e` compatibility constant).
///
/// Matching OTP 29, the registry does not enforce a hard 8,192-table cap by
/// default; callers may install an explicit ceiling with
/// [`CoreEtsRegistry::set_max_tables`].
pub const DEFAULT_MAX_TABLES: u32 = 8_192;

// ============================================================================
// Options & Type Conversions
// ============================================================================

#[inline(always)]
const fn to_heap_table_type(t: TableType) -> EtsTableType {
    match t {
        TableType::Set => EtsTableType::Set,
        TableType::OrderedSet => EtsTableType::OrderedSet,
        TableType::Bag => EtsTableType::Bag,
        TableType::DuplicateBag => EtsTableType::DuplicateBag,
    }
}

/// Options accepted by [`CoreEtsRegistry::create_table`].
#[derive(Clone)]
pub struct CoreEtsCreateOptions {
    /// Logical table kind (`set`, `ordered_set`, `bag`, `duplicate_bag`).
    pub table_type: TableType,
    /// Read/write access policy (`public`, `protected`, `private`).
    pub access: AccessMode,
    /// Whether the name atom also acts as a public table handle.
    pub named_table: bool,
    /// One-based tuple key element index (default `1`).
    pub keypos_1based: usize,
    /// Requested `read_concurrency` flag.
    pub read_concurrency: bool,
    /// Requested `write_concurrency` policy.
    pub write_concurrency: WriteConcurrency,
    /// Requested `compressed` flag.
    pub compressed: bool,
    /// Requested `decentralized_counters` flag.
    pub decentralized_counters: bool,
    /// Optional 3-tuple heir `(heir_pid, detached_heir_data)` delivering `'ETS-TRANSFER'`.
    pub heir: Option<(RawWord, DetachedRow)>,
    /// Optional 2-tuple silent heir `heir_pid` (`{heir, Pid}`) transferring without a message.
    pub silent_heir: Option<RawWord>,
}

impl Default for CoreEtsCreateOptions {
    fn default() -> Self {
        Self {
            table_type: TableType::Set,
            access: AccessMode::Protected,
            named_table: false,
            keypos_1based: 1,
            read_concurrency: false,
            write_concurrency: WriteConcurrency::Off,
            compressed: false,
            decentralized_counters: false,
            heir: None,
            silent_heir: None,
        }
    }
}

/// Typed `{'ETS-TRANSFER', Tab, FromPid, Data}` event produced by `give_away/3`
/// or owner process exit with a live 3-tuple heir.
#[derive(Clone)]
pub struct CoreEtsOwnerTransfer {
    /// Recipient process pid.
    pub recipient: RawWord,
    /// Whether the table is a `named_table` (determines `Tab` handle shape).
    pub named_table: bool,
    /// Current table name atom index.
    pub name_atom: u32,
    /// Table reference payload ID (`ETS_TID_REF_FLAG | table_id`).
    pub tid_ref_id: u64,
    /// Exiting or transferring owner pid.
    pub previous_owner: RawWord,
    /// Detached gift or heir payload in `SPACE_DETACHED`.
    pub data: DetachedRow,
}

impl CoreEtsOwnerTransfer {
    /// Allocates or returns the BEAM table handle (`Name` for `named_table`, `TidRef` otherwise).
    #[inline]
    pub fn table_handle_in_heap(&self, heap: &mut HeapMut<'_>) -> RawWord {
        if self.named_table {
            RawWord::atom(self.name_atom)
        } else {
            heap.alloc_local_ref(self.tid_ref_id)
        }
    }

    /// Materializes `{'ETS-TRANSFER', Tab, FromPid, Data}` directly onto `heap`.
    pub fn build_transfer_message_in_heap(
        &self,
        heap: &mut HeapMut<'_>,
        atoms: &AtomTable,
    ) -> RawWord {
        let tag = RawWord::atom(atoms.intern("ETS-TRANSFER"));
        let tab = self.table_handle_in_heap(heap);
        let data = self.data.copy_to_heap(heap, self.data.root);
        heap.alloc_tuple(&[tag, tab, self.previous_owner, data])
    }
}

/// Batch outcome of [`CoreEtsRegistry::handle_owner_exit`].
pub struct CoreEtsOwnerExitBatch {
    /// Live-heir ownership transfers awaiting `'ETS-TRANSFER'` mailbox delivery.
    pub transfers: Vec<CoreEtsOwnerTransfer>,
    /// Tables removed and dropped because no live heir existed.
    pub destroyed_tables: Vec<TableId>,
}

// ============================================================================
// CoreEtsTable
// ============================================================================

struct CoreEtsTableMetadata {
    name_atom: u32,
    owner_pid: RawWord,
    access: AccessMode,
    heir: Option<(RawWord, Option<DetachedRow>)>,
}

#[derive(Default)]
struct CoreEtsFixationState {
    processes: Vec<(RawWord, usize)>,
    total: usize,
    first_fix_unix_micros: Option<u64>,
    first_fix_monotonic_nanos: Option<i64>,
}

/// The processes `erts_internal:ets_super_user(true)` marked
/// (`F_ETS_SUPER_USER` in `erl_db.c`): no table's access mode denies them.
#[derive(Default)]
struct EtsSuperUsers {
    has_any: AtomicBool,
    pids: RwLock<Vec<RawWord>>,
}

impl EtsSuperUsers {
    #[inline(always)]
    fn contains(&self, pid: RawWord) -> bool {
        if !self.has_any.load(AtomicOrdering::Acquire) {
            return false;
        }
        self.pids
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .contains(&pid)
    }

    fn set(&self, pid: RawWord, on: bool) {
        if !on && !self.has_any.load(AtomicOrdering::Acquire) {
            return;
        }
        let mut pids = self
            .pids
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        pids.retain(|&p| p != pid);
        if on {
            pids.push(pid);
        }
        self.has_any
            .store(!pids.is_empty(), AtomicOrdering::Release);
    }
}

#[inline(always)]
const fn access_to_u8(access: AccessMode) -> u8 {
    match access {
        AccessMode::Public => 0,
        AccessMode::Protected => 1,
        AccessMode::Private => 2,
    }
}

#[inline(always)]
const fn u8_to_access(raw: u8) -> AccessMode {
    match raw {
        0 => AccessMode::Public,
        1 => AccessMode::Protected,
        _ => AccessMode::Private,
    }
}

type CompiledMsAndHeads = (Arc<CompiledMatchSpec>, Option<Box<[RawWord]>>);

struct CachedLiteralMs {
    lit_ptr: usize,
    lit_version: u64,
    atoms_ptr: usize,
    ms_raw: u64,
    ms: Arc<CompiledMatchSpec>,
    heads: Box<[RawWord]>,
}

#[derive(Default)]
struct LiteralMsCache {
    slots: [Option<CachedLiteralMs>; 4],
    next_evict: usize,
}

struct EtsTableQuotaReservation {
    account: Mutex<Option<Weak<dreamvm_core_heap::quota::IsolateQuotaAccount>>>,
}

impl EtsTableQuotaReservation {
    fn none() -> Self {
        Self {
            account: Mutex::new(None),
        }
    }

    fn try_acquire() -> Result<Self, HeapErr> {
        if !dreamvm_core_heap::quota::has_active_isolate_quota() {
            return Ok(Self::none());
        }
        let acquired = dreamvm_core_heap::quota::with_current_isolate_quota(|acct| {
            if acct.try_acquire_ets_table() {
                Ok(Some(Arc::downgrade(acct)))
            } else {
                Err(HeapErr::SystemLimit)
            }
        });
        match acquired {
            Some(Ok(weak)) => Ok(Self {
                account: Mutex::new(weak),
            }),
            Some(Err(e)) => Err(e),
            None => Ok(Self::none()),
        }
    }

    fn release(&self) {
        let weak = self
            .account
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        if let Some(weak) = weak
            && let Some(acct) = weak.upgrade()
        {
            acct.release_ets_table();
        }
    }
}

impl Drop for EtsTableQuotaReservation {
    fn drop(&mut self) {
        self.release();
    }
}

/// The 64-bit words a fresh table's own structures account for in `ets:info(T, memory)`.
fn base_words(table: &EtsTable) -> u64 {
    (table.base_bytes() / core::mem::size_of::<RawWord>()) as u64
}

/// Admission estimate of the bytes a new table's own structures take, charged
/// against an isolate's ETS byte quota before the table is allocated. The
/// table's reported memory instead reads its real allocations
/// ([`EtsTable::base_bytes`]).
fn estimate_new_table_bytes(
    table_type: TableType,
    access: AccessMode,
    effective_rc: bool,
    effective_wc: WriteConcurrency,
    effective_dc: bool,
) -> usize {
    let use_catree = table_type == TableType::OrderedSet
        && access != AccessMode::Private
        && matches!(effective_wc, WriteConcurrency::On | WriteConcurrency::Auto);
    let storage_bytes = match table_type {
        TableType::OrderedSet => {
            if use_catree {
                512
            } else {
                256
            }
        }
        TableType::Set | TableType::Bag | TableType::DuplicateBag => {
            let locks: usize = if access == AccessMode::Private {
                1
            } else {
                match effective_wc {
                    WriteConcurrency::Off => 1,
                    WriteConcurrency::On => 64,
                    WriteConcurrency::Auto => {
                        if effective_rc {
                            128
                        } else {
                            64
                        }
                    }
                    WriteConcurrency::ExplicitLocks(n) => {
                        (n.clamp(64, 32_768).next_power_of_two()) as usize
                    }
                }
            };
            locks.saturating_mul(128).max(512)
        }
    };
    let stripe_bytes = if effective_dc || use_catree {
        64 * 128
    } else {
        0
    };
    storage_bytes.saturating_add(stripe_bytes)
}

#[cold]
#[inline(never)]
fn set_ets_cause(cause: &'static str) {
    dreamvm_core_bif::registry::set_error_cause(cause);
}

#[inline]
fn resolve_table_with_cause(
    ets: &CoreEtsRegistry,
    heap: &HeapMut<'_>,
    tab: RawWord,
) -> Option<Arc<CoreEtsTable>> {
    if let Some(table) = ets.resolve_table(heap, tab) {
        return Some(table);
    }
    set_ets_cause(if is_ets_tab_handle(heap, tab) {
        "id"
    } else {
        "type"
    });
    None
}

/// Resolves the VM's live local node atom from `atoms.node_table()`, falling back
/// to `'nonode@nohost'` when distribution has not assigned a local node name.
#[inline]
fn resolve_local_node_atom(atoms: &AtomTable) -> u32 {
    if let Some((name, _)) = atoms.node_table().and_then(|n| n.local()) {
        atoms.intern(&name)
    } else {
        atoms.intern("nonode@nohost")
    }
}

/// ETS table wrapping `dreamvm_core_heap::ets_full::EtsTable` with
/// access control, owner/heir metadata, fixation tracking, and per-table `OriginAlloc<Ets>` memory reporting.
pub struct CoreEtsTable {
    id: TableId,
    tid_ref_id: u64,
    table_type: TableType,
    named_table: bool,
    keypos_1based: usize,
    initial_private: bool,
    read_concurrency: bool,
    write_concurrency: WriteConcurrency,
    compressed: bool,
    decentralized_counters: bool,
    atoms_ptr: usize,
    base_ets_words: u64,
    alive_in_registry: AtomicBool,
    registered_name_atom: AtomicU32,
    rename_seq: AtomicU64,
    owner_pid_raw: AtomicU64,
    access_raw: AtomicU8,
    metadata: RwLock<CoreEtsTableMetadata>,
    fixation: Mutex<CoreEtsFixationState>,
    mutation_lock: RwLock<()>,
    literal_ms_cache: RwLock<LiteralMsCache>,
    table: Arc<EtsTable>,
    super_users: Arc<EtsSuperUsers>,
    quota_reservation: EtsTableQuotaReservation,
}

/// A table's mutation lock plus the postponed destructors of rows retired while
/// it is held. `lock` is declared first so it is released before they run.
struct MutationGuard<G> {
    _lock: G,
    _retired: DeferredRetirement,
}

impl CoreEtsTable {
    /// Shared guard for point operations and scans: allows concurrent readers
    /// and shard-level writers while serializing against multi-step exclusive
    /// operations (`select_replace`, multi-row `insert`/`insert_new`, and
    /// `delete_all_objects`).
    ///
    /// Destructors of resources held by rows this call retires run after the
    /// guard is released, so they may use the table.
    #[inline(always)]
    fn mutation_read(&self) -> MutationGuard<std::sync::RwLockReadGuard<'_, ()>> {
        let retired = DeferredRetirement::begin();
        MutationGuard {
            _lock: self
                .mutation_lock
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
            _retired: retired,
        }
    }

    /// Exclusive guard for multi-step table mutations (`select_replace/2`,
    /// multi-row `insert/2`/`insert_new/2`, and `delete_all_objects/1`).
    #[inline(always)]
    fn mutation_write(&self) -> MutationGuard<std::sync::RwLockWriteGuard<'_, ()>> {
        let retired = DeferredRetirement::begin();
        MutationGuard {
            _lock: self
                .mutation_lock
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
            _retired: retired,
        }
    }

    /// Runs `f` while holding the table's shared mutation guard, as a point
    /// operation in flight does. For tests that order other operations behind a
    /// running one.
    #[doc(hidden)]
    pub fn with_mutation_read_held<R>(&self, f: impl FnOnce() -> R) -> R {
        let _lock = self.mutation_read();
        f()
    }

    /// [`Self::mutation_read`] for a call addressed through `via_name`, refusing
    /// (`badarg`, cause `id`) once a rename has retired that name.
    #[inline(always)]
    fn mutation_read_via(
        &self,
        via_name: Option<u32>,
    ) -> Result<MutationGuard<std::sync::RwLockReadGuard<'_, ()>>, HeapErr> {
        let guard = self.mutation_read();
        if self.name_is_current(via_name) {
            Ok(guard)
        } else {
            set_ets_cause("id");
            Err(HeapErr::BadArg)
        }
    }

    /// Exclusive counterpart of [`Self::mutation_read_via`].
    #[inline(always)]
    fn mutation_write_via(
        &self,
        via_name: Option<u32>,
    ) -> Result<MutationGuard<std::sync::RwLockWriteGuard<'_, ()>>, HeapErr> {
        let guard = self.mutation_write();
        if self.name_is_current(via_name) {
            Ok(guard)
        } else {
            set_ets_cause("id");
            Err(HeapErr::BadArg)
        }
    }

    /// Whether a call addressed through `via_name` still names this table.
    ///
    /// Checked while holding the table lock; `rename_table` publishes the new
    /// name under the exclusive lock, so a call either completes under the name
    /// it was admitted with or sees the new one. Calls addressed by table id
    /// pass `None`.
    #[inline(always)]
    fn name_is_current(&self, via_name: Option<u32>) -> bool {
        via_name.is_none_or(|n| self.registered_name_atom.load(AtomicOrdering::Acquire) == n)
    }

    /// The calling process, for the `{self}` and `node()` of a match spec.
    #[inline(always)]
    fn process(&self, caller: RawWord, atoms: &AtomTable) -> LocalProcess {
        LocalProcess {
            self_pid: caller,
            node: resolve_local_node_atom(atoms),
        }
    }

    /// Whether the underlying storage backend was created in private-table mode
    /// (`ets:new/2` with `private` access), which stays frozen across later
    /// `ets:setopts/2` protection changes.
    #[inline(always)]
    #[must_use]
    pub const fn is_backend_private(&self) -> bool {
        self.initial_private
    }

    #[inline]
    fn compile_or_cached_ms(
        &self,
        heap: &mut HeapMut<'_>,
        atoms: &AtomTable,
        ms_word: RawWord,
    ) -> Result<CompiledMsAndHeads, HeapErr> {
        if (ms_word.0 & TAG_MASK) == TAG_CONS
            && ms_word.ptr_space() == SPACE_LITERAL
            && !heap.lit.is_empty()
        {
            let lit_ptr = heap.lit.as_ptr() as usize;
            let lit_version = heap.lit.version();
            let atoms_ptr = core::ptr::from_ref(atoms) as usize;
            {
                let guard = self
                    .literal_ms_cache
                    .read()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                for entry in guard.slots.iter().flatten() {
                    if entry.ms_raw == ms_word.0
                        && entry.lit_ptr == lit_ptr
                        && entry.lit_version == lit_version
                        && entry.atoms_ptr == atoms_ptr
                    {
                        return Ok((Arc::clone(&entry.ms), Some(entry.heads.clone())));
                    }
                }
            }
            let ms = Arc::new(CompiledMatchSpec::compile_from_heap(heap, atoms, ms_word)?);
            let heads = ms_heads(heap, ms_word).into_boxed_slice();
            let mut guard = self
                .literal_ms_cache
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let idx = guard.next_evict & 3;
            guard.next_evict = guard.next_evict.wrapping_add(1);
            guard.slots[idx] = Some(CachedLiteralMs {
                lit_ptr,
                lit_version,
                atoms_ptr,
                ms_raw: ms_word.0,
                ms: Arc::clone(&ms),
                heads: heads.clone(),
            });
            return Ok((ms, Some(heads)));
        }
        let ms = Arc::new(CompiledMatchSpec::compile_from_heap(heap, atoms, ms_word)?);
        Ok((ms, None))
    }

    /// Internal table identifier.
    #[inline(always)]
    #[must_use]
    pub const fn id(&self) -> TableId {
        self.id
    }

    /// Reference ID encoded into anonymous `HDR_LOCAL_REF` handles (`ETS_TID_REF_FLAG | id`).
    #[inline(always)]
    #[must_use]
    pub const fn tid_ref_id(&self) -> u64 {
        self.tid_ref_id
    }

    /// Logical ETS table type (`Set`, `OrderedSet`, `Bag`, `DuplicateBag`).
    #[inline(always)]
    #[must_use]
    pub const fn table_type(&self) -> TableType {
        self.table_type
    }

    /// Whether the table is registered by name (`named_table`).
    #[inline(always)]
    #[must_use]
    pub const fn named_table(&self) -> bool {
        self.named_table
    }

    /// One-based tuple key field position.
    #[inline(always)]
    #[must_use]
    pub const fn keypos_1based(&self) -> usize {
        self.keypos_1based
    }

    /// Effective `read_concurrency` status flag.
    #[inline(always)]
    #[must_use]
    pub const fn read_concurrency(&self) -> bool {
        self.read_concurrency
    }

    /// Effective `write_concurrency` status flag.
    #[inline(always)]
    #[must_use]
    pub const fn write_concurrency(&self) -> WriteConcurrency {
        self.write_concurrency
    }

    /// Effective `compressed` status flag.
    #[inline(always)]
    #[must_use]
    pub const fn compressed(&self) -> bool {
        self.compressed
    }

    /// Effective `decentralized_counters` status flag.
    #[inline(always)]
    #[must_use]
    pub const fn decentralized_counters(&self) -> bool {
        self.decentralized_counters
    }

    /// Current table name atom index.
    #[inline]
    #[must_use]
    pub fn name_atom(&self) -> u32 {
        self.metadata
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .name_atom
    }

    /// Current owner process pid word.
    #[inline(always)]
    #[must_use]
    pub fn owner_pid(&self) -> RawWord {
        RawWord(self.owner_pid_raw.load(AtomicOrdering::Acquire))
    }

    /// Current access mode (`Public`, `Protected`, `Private`).
    #[inline(always)]
    #[must_use]
    pub fn access(&self) -> AccessMode {
        u8_to_access(self.access_raw.load(AtomicOrdering::Acquire))
    }

    /// Current heir pid, if configured.
    #[inline]
    #[must_use]
    pub fn heir_pid(&self) -> Option<RawWord> {
        self.metadata
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .heir
            .as_ref()
            .map(|(pid, _)| *pid)
    }

    /// Checks whether `caller` is permitted to read this table.
    #[inline(always)]
    #[must_use]
    pub fn can_read(&self, caller: RawWord) -> bool {
        self.access() != AccessMode::Private
            || self.owner_pid() == caller
            || self.super_users.contains(caller)
    }

    /// Checks whether `caller` is permitted to write to this table.
    #[inline(always)]
    #[must_use]
    pub fn can_write(&self, caller: RawWord) -> bool {
        self.access() == AccessMode::Public
            || self.owner_pid() == caller
            || self.super_users.contains(caller)
    }

    /// Returns the number of objects stored in this table.
    #[inline]
    #[must_use]
    pub fn len(&self) -> usize {
        let _lock = self.mutation_read();
        self.table.len()
    }

    /// Returns `true` if the table has zero stored objects.
    #[inline]
    #[must_use]
    pub fn is_empty(&self) -> bool {
        let _lock = self.mutation_read();
        self.table.is_empty()
    }

    /// Returns `true` if any process holds a `safe_fixtable` lock on this table.
    #[inline]
    #[must_use]
    pub fn is_fixed(&self) -> bool {
        self.table.is_fixed()
    }

    /// Returns per-table memory footprint in 64-bit BEAM words tracked via `OriginAlloc<Ets>`.
    #[must_use]
    pub fn memory_words(&self) -> u64 {
        let heir_words = self
            .metadata
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .heir
            .as_ref()
            .and_then(|(_, d)| d.as_ref())
            .map_or(0_u64, |r| r.words.len() as u64);
        let (word_count, obj_count) = {
            let _lock = self.mutation_read();
            (self.table.word_count(), self.table.len() as u64)
        };
        let floor = 32_u64.saturating_add(obj_count.saturating_mul(6));
        self.base_ets_words
            .saturating_add(word_count)
            .saturating_add(heir_words)
            .max(floor)
    }

    /// Returns the underlying `dreamvm_core_heap::ets_full::EtsTable`.
    #[inline(always)]
    #[must_use]
    pub const fn inner(&self) -> &Arc<EtsTable> {
        &self.table
    }

    /// Public handle term (`Name` atom for `named_table`, `HDR_LOCAL_REF` otherwise).
    #[inline]
    pub fn public_handle_in_heap(&self, heap: &mut HeapMut<'_>) -> RawWord {
        if self.named_table {
            RawWord::atom(self.name_atom())
        } else {
            heap.alloc_local_ref(self.tid_ref_id)
        }
    }

    /// Updates nested per-process fixation counts and timestamps for `ets:safe_fixtable/2`.
    pub fn safe_fixtable(&self, caller: RawWord, fix: bool) {
        let mut guard = self
            .fixation
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if fix {
            let was_empty = guard.total == 0;
            if let Some((_, count)) = guard.processes.iter_mut().find(|(p, _)| *p == caller) {
                *count = count.saturating_add(1);
            } else {
                guard.processes.push((caller, 1));
            }
            guard.total = guard.total.saturating_add(1);
            if was_empty {
                let micros = (dreamvm_core_heap::clock::system_time_ns().max(0) as u64) / 1_000;
                guard.first_fix_unix_micros = Some(micros);
                guard.first_fix_monotonic_nanos =
                    Some(dreamvm_core_heap::clock::monotonic_time_ns());
            }
            self.table.set_fixed(true);
        } else if let Some(idx) = guard.processes.iter().position(|(p, _)| *p == caller)
            && let Some(entry) = guard.processes.get_mut(idx)
        {
            if entry.1 > 1 {
                entry.1 -= 1;
            } else {
                guard.processes.swap_remove(idx);
            }
            guard.total = guard.total.saturating_sub(1);
            if guard.total == 0 {
                guard.first_fix_unix_micros = None;
                guard.first_fix_monotonic_nanos = None;
            }
            self.table.set_fixed(false);
        }
    }

    /// Releases all nested fixation counts held by an exiting process.
    pub fn release_fixations_for_pid(&self, pid: RawWord) {
        let mut guard = self
            .fixation
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(idx) = guard.processes.iter().position(|(p, _)| *p == pid) {
            let (_, count) = guard.processes.swap_remove(idx);
            guard.total = guard.total.saturating_sub(count);
            for _ in 0..count {
                self.table.set_fixed(false);
            }
            if guard.total == 0 {
                guard.first_fix_unix_micros = None;
                guard.first_fix_monotonic_nanos = None;
            }
        }
    }

    /// Hot zero-allocation immediate `lookup_element` probe (`0` heap allocations, `0` `sret` spills).
    ///
    /// `via_name` is the name atom the call addressed the table by (`None` when it
    /// used a table id). It is validated together with the access check once the
    /// operation holds the table lock, as OTP's `db_get_table` does, so a rename that
    /// retired the name fails the call with `badarg` instead of reaching the table.
    #[inline(always)]
    #[must_use]
    pub fn lookup_immediate_element(
        &self,
        caller: RawWord,
        via_name: Option<u32>,
        key: RawWord,
        pos_1based: usize,
    ) -> Option<RawWord> {
        if !self.can_read(caller) {
            return None;
        }
        let _lock = self.mutation_read();
        if !self.name_is_current(via_name) {
            return None;
        }
        self.table.lookup_small_or_atom_probe(key, pos_1based)
    }

    /// Inserts one tuple or a proper list of tuples atomically after validating every tuple.
    ///
    /// `via_name` is the name atom the call addressed the table by (`None` when it
    /// used a table id). It is validated together with the access check once the
    /// operation holds the table lock, as OTP's `db_get_table` does, so a rename that
    /// retired the name fails the call with `badarg` instead of reaching the table.
    ///
    /// # Errors
    /// Returns `HeapErr::BadArg` on denied write access, non-tuple input, improper list,
    /// or any tuple whose arity is less than `keypos_1based`.
    #[inline]
    pub fn insert_in_heap(
        &self,
        heap: &mut HeapMut<'_>,
        caller: RawWord,
        via_name: Option<u32>,
        obj_or_list: RawWord,
    ) -> Result<(), HeapErr> {
        if !self.can_write(caller) {
            set_ets_cause("access");
            return Err(HeapErr::BadArg);
        }
        if heap.object_tail(obj_or_list, TAG_TUPLE).is_some() {
            validate_tuple_arity(heap, obj_or_list, self.keypos_1based)?;
            let _quota_res = reserve_ets_quota_bytes(
                dreamvm_core_heap::ets_full::estimate_ets_term_bytes(heap, obj_or_list),
            )?;
            let _lock = self.mutation_read_via(via_name)?;
            return self.table.insert_in_heap(heap, obj_or_list);
        }
        if obj_or_list.is_nil() {
            return Ok(());
        }
        if heap.object_tail(obj_or_list, TAG_CONS).is_some() {
            let rows = collect_validated_tuple_list(heap, obj_or_list, self.keypos_1based)?;
            let _quota_res = if dreamvm_core_heap::quota::has_active_isolate_quota() {
                let est = rows.iter().fold(0usize, |acc, &r| {
                    acc.saturating_add(dreamvm_core_heap::ets_full::estimate_ets_term_bytes(
                        heap, r,
                    ))
                });
                reserve_ets_quota_bytes(est)?
            } else {
                None
            };
            let _lock = self.mutation_write_via(via_name)?;
            return self.table.insert_many_in_heap(heap, &rows);
        }
        Err(HeapErr::BadArg)
    }

    /// Inserts one tuple or a proper list of tuples only if none of the keys already exist.
    ///
    /// # Errors
    /// Returns `HeapErr::BadArg` on denied write access, malformed input, or short tuples.
    #[inline]
    pub fn insert_new_in_heap(
        &self,
        heap: &mut HeapMut<'_>,
        caller: RawWord,
        via_name: Option<u32>,
        obj_or_list: RawWord,
    ) -> Result<bool, HeapErr> {
        if !self.can_write(caller) {
            set_ets_cause("access");
            return Err(HeapErr::BadArg);
        }
        if obj_or_list.is_nil() {
            return Ok(true);
        }
        if heap.object_tail(obj_or_list, TAG_TUPLE).is_some() {
            validate_tuple_arity(heap, obj_or_list, self.keypos_1based)?;
            let _quota_res = reserve_ets_quota_bytes(
                dreamvm_core_heap::ets_full::estimate_ets_term_bytes(heap, obj_or_list),
            )?;
            let _lock = self.mutation_read_via(via_name)?;
            return self.table.insert_new_in_heap(heap, obj_or_list);
        }
        if heap.object_tail(obj_or_list, TAG_CONS).is_some() {
            let rows = collect_validated_tuple_list(heap, obj_or_list, self.keypos_1based)?;
            let _quota_res = if dreamvm_core_heap::quota::has_active_isolate_quota() {
                let est = rows.iter().fold(0usize, |acc, &r| {
                    acc.saturating_add(dreamvm_core_heap::ets_full::estimate_ets_term_bytes(
                        heap, r,
                    ))
                });
                reserve_ets_quota_bytes(est)?
            } else {
                None
            };
            let _lock = self.mutation_write_via(via_name)?;
            return self.table.insert_new_many_in_heap(heap, &rows);
        }
        Err(HeapErr::BadArg)
    }

    /// `ets:lookup/2`.
    ///
    /// `via_name` is the name atom the call addressed the table by (`None` when it
    /// used a table id). It is validated together with the access check once the
    /// operation holds the table lock, as OTP's `db_get_table` does, so a rename that
    /// retired the name fails the call with `badarg` instead of reaching the table.
    ///
    /// # Errors
    /// Returns `HeapErr::BadArg` when `caller` lacks read access.
    #[inline]
    pub fn lookup_in_heap(
        &self,
        heap: &mut HeapMut<'_>,
        caller: RawWord,
        via_name: Option<u32>,
        key: RawWord,
    ) -> Result<RawWord, HeapErr> {
        if !self.can_read(caller) {
            set_ets_cause("access");
            return Err(HeapErr::BadArg);
        }
        let _lock = self.mutation_read_via(via_name)?;
        Ok(self.table.lookup_in_heap(heap, key))
    }

    /// `ets:lookup_element/3`.
    ///
    /// `via_name` is the name atom the call addressed the table by (`None` when it
    /// used a table id). It is validated together with the access check once the
    /// operation holds the table lock, as OTP's `db_get_table` does, so a rename that
    /// retired the name fails the call with `badarg` instead of reaching the table.
    ///
    /// # Errors
    /// Returns `HeapErr::BadArg` on denied read access, missing key, or invalid `pos_1based`.
    #[inline]
    pub fn lookup_element_in_heap(
        &self,
        heap: &mut HeapMut<'_>,
        caller: RawWord,
        via_name: Option<u32>,
        key: RawWord,
        pos_1based: usize,
    ) -> Result<RawWord, HeapErr> {
        if !self.can_read(caller) {
            set_ets_cause("access");
            return Err(HeapErr::BadArg);
        }
        if pos_1based == 0 {
            return Err(HeapErr::BadArg);
        }
        let _lock = self.mutation_read_via(via_name)?;
        let val =
            self.table
                .lookup_element_default_in_heap(heap, key, pos_1based, RawWord::NON_VALUE)?;
        if val == RawWord::NON_VALUE {
            set_ets_cause("badkey");
            return Err(HeapErr::BadArg);
        }
        Ok(val)
    }

    /// `ets:lookup_element/4` (OTP 26+/29 default value when key is missing).
    ///
    /// `via_name` is the name atom the call addressed the table by (`None` when it
    /// used a table id). It is validated together with the access check once the
    /// operation holds the table lock, as OTP's `db_get_table` does, so a rename that
    /// retired the name fails the call with `badarg` instead of reaching the table.
    ///
    /// # Errors
    /// Returns `HeapErr::BadArg` on denied read access, `pos_1based == 0`, or `pos_1based` out
    /// of bounds for a present key.
    #[inline]
    pub fn lookup_element_default_in_heap(
        &self,
        heap: &mut HeapMut<'_>,
        caller: RawWord,
        via_name: Option<u32>,
        key: RawWord,
        pos_1based: usize,
        default_val: RawWord,
    ) -> Result<RawWord, HeapErr> {
        if !self.can_read(caller) {
            set_ets_cause("access");
            return Err(HeapErr::BadArg);
        }
        let _lock = self.mutation_read_via(via_name)?;
        self.table
            .lookup_element_default_in_heap(heap, key, pos_1based, default_val)
    }

    /// `ets:member/2`.
    ///
    /// `via_name` is the name atom the call addressed the table by (`None` when it
    /// used a table id). It is validated together with the access check once the
    /// operation holds the table lock, as OTP's `db_get_table` does, so a rename that
    /// retired the name fails the call with `badarg` instead of reaching the table.
    ///
    /// # Errors
    /// Returns `HeapErr::BadArg` on denied read access.
    #[inline]
    pub fn member_in_heap(
        &self,
        heap: &HeapMut<'_>,
        caller: RawWord,
        via_name: Option<u32>,
        key: RawWord,
    ) -> Result<bool, HeapErr> {
        if !self.can_read(caller) {
            set_ets_cause("access");
            return Err(HeapErr::BadArg);
        }
        let _lock = self.mutation_read_via(via_name)?;
        Ok(self.table.member_in_heap(heap, key))
    }

    /// `ets:take/2`.
    ///
    /// # Errors
    /// Returns `HeapErr::BadArg` on denied write access.
    #[inline]
    pub fn take_in_heap(
        &self,
        heap: &mut HeapMut<'_>,
        caller: RawWord,
        via_name: Option<u32>,
        key: RawWord,
    ) -> Result<RawWord, HeapErr> {
        if !self.can_write(caller) {
            set_ets_cause("access");
            return Err(HeapErr::BadArg);
        }
        let _lock = self.mutation_read_via(via_name)?;
        Ok(self.table.take_in_heap(heap, key))
    }

    /// `ets:delete/2`.
    ///
    /// # Errors
    /// Returns `HeapErr::BadArg` on denied write access.
    #[inline]
    pub fn delete_key_in_heap(
        &self,
        heap: &HeapMut<'_>,
        caller: RawWord,
        via_name: Option<u32>,
        key: RawWord,
    ) -> Result<(), HeapErr> {
        if !self.can_write(caller) {
            set_ets_cause("access");
            return Err(HeapErr::BadArg);
        }
        let _lock = self.mutation_read_via(via_name)?;
        let _ = self.table.delete_key_in_heap(heap, key);
        Ok(())
    }

    /// `ets:delete_object/2`.
    ///
    /// # Errors
    /// Returns `HeapErr::BadArg` on denied write access or malformed object tuple.
    #[inline]
    pub fn delete_object_in_heap(
        &self,
        heap: &HeapMut<'_>,
        caller: RawWord,
        via_name: Option<u32>,
        obj: RawWord,
    ) -> Result<(), HeapErr> {
        if !self.can_write(caller) {
            set_ets_cause("access");
            return Err(HeapErr::BadArg);
        }
        let _lock = self.mutation_read_via(via_name)?;
        let _ = self.table.delete_object_in_heap(heap, obj)?;
        Ok(())
    }

    /// `ets:delete_all_objects/1`.
    ///
    /// # Errors
    /// Returns `HeapErr::BadArg` on denied write access.
    #[inline]
    pub fn delete_all_objects(
        &self,
        caller: RawWord,
        via_name: Option<u32>,
    ) -> Result<(), HeapErr> {
        let _ = self.delete_all_objects_counted(caller, via_name)?;
        Ok(())
    }

    /// Atomically clears all objects and returns the removed object count (`ets:internal_delete_all/2`).
    ///
    /// # Errors
    /// Returns `HeapErr::BadArg` on denied write access.
    #[inline]
    pub fn delete_all_objects_counted(
        &self,
        caller: RawWord,
        via_name: Option<u32>,
    ) -> Result<usize, HeapErr> {
        if !self.can_write(caller) {
            set_ets_cause("access");
            return Err(HeapErr::BadArg);
        }
        let _lock = self.mutation_write_via(via_name)?;
        Ok(self.table.delete_all_objects_counted())
    }

    /// `ets:update_element/3,4`.
    ///
    /// # Errors
    /// Returns `HeapErr::BadArg` on denied write access, `bag`/`duplicate_bag`, or invalid update spec/default.
    #[inline]
    pub fn update_element_in_heap(
        &self,
        heap: &mut HeapMut<'_>,
        caller: RawWord,
        via_name: Option<u32>,
        key: RawWord,
        spec: RawWord,
        default_tuple: Option<RawWord>,
    ) -> Result<bool, HeapErr> {
        if !self.can_write(caller) {
            set_ets_cause("access");
            return Err(HeapErr::BadArg);
        }
        if let Some(def_row) = default_tuple
            && validate_tuple_arity(heap, def_row, self.keypos_1based).is_err()
        {
            set_ets_cause("default");
            return Err(HeapErr::BadArg);
        }
        // `do_update_element` fails a bag without extended error_info cause.
        if self.table_type.is_bag() {
            return Err(HeapErr::BadArg);
        }
        if let Some(def_row) = default_tuple {
            let existing = {
                let _lock = self.mutation_read_via(via_name)?;
                lookup_first_row_in_heap(&self.table, heap, key)
            };
            let target_row = existing.unwrap_or(def_row);
            let target_arity = tuple_arity_in_heap(heap, target_row)?;
            let updates =
                parse_element_updates_against_arity(heap, spec, self.keypos_1based, target_arity)?;
            let mut default_quota_checked = false;
            let exists = existing.is_some();
            // Run isolate quota enforcement outside `mutation_read()` so synchronous
            // audit hooks may inspect or mutate ETS tables without deadlocking.
            if dreamvm_core_heap::quota::has_active_isolate_quota() {
                let mut est = updates.iter().fold(0usize, |acc, &(_, v)| {
                    acc.saturating_add(dreamvm_core_heap::ets_full::estimate_ets_term_bytes(
                        heap, v,
                    ))
                });
                if !exists {
                    est = est.saturating_add(dreamvm_core_heap::ets_full::estimate_ets_term_bytes(
                        heap, def_row,
                    ));
                    est = est.saturating_add(dreamvm_core_heap::ets_full::estimate_ets_term_bytes(
                        heap, key,
                    ));
                    default_quota_checked = true;
                }
                let ok = dreamvm_core_heap::quota::with_current_isolate_quota(|acct| {
                    acct.enforce_ets_bytes(est)
                })
                .unwrap_or(true);
                if !ok {
                    return Err(HeapErr::SystemLimit);
                }
            }
            // Apply updates to the default row before publishing via `insert_new_in_heap`,
            // avoiding any window where an un-updated default row is visible or clobbers a
            // concurrent insert.
            loop {
                {
                    let _lock = self.mutation_read_via(via_name)?;
                    match self.table.update_element_in_heap(heap, key, &updates) {
                        Ok(true) => return Ok(true),
                        Ok(false) => {}
                        Err(HeapErr::BadArg) => {
                            set_ets_cause("position");
                            return Err(HeapErr::BadArg);
                        }
                        Err(e) => return Err(e),
                    }
                }
                if !default_quota_checked && dreamvm_core_heap::quota::has_active_isolate_quota() {
                    let est = dreamvm_core_heap::ets_full::estimate_ets_term_bytes(heap, def_row)
                        .saturating_add(dreamvm_core_heap::ets_full::estimate_ets_term_bytes(
                            heap, key,
                        ));
                    let ok = dreamvm_core_heap::quota::with_current_isolate_quota(|acct| {
                        acct.enforce_ets_bytes(est)
                    })
                    .unwrap_or(true);
                    if !ok {
                        return Err(HeapErr::SystemLimit);
                    }
                    default_quota_checked = true;
                }
                let final_tuple = patch_and_apply_default_tuple(
                    heap,
                    def_row,
                    self.keypos_1based,
                    key,
                    &updates,
                )?;
                let _lock = self.mutation_read_via(via_name)?;
                if self.table.insert_new_in_heap(heap, final_tuple)? {
                    return Ok(true);
                }
            }
        }

        // Single-probe zero-`Vec` fast path for valid `{Pos, Val}` tuple spec!
        if let Ok(pair) = parse_pos_val_pair(heap, spec)
            && pair.0 != 0
            && pair.0 != self.keypos_1based
        {
            if dreamvm_core_heap::quota::has_active_isolate_quota() {
                let exists = {
                    let _lock = self.mutation_read_via(via_name)?;
                    self.table.member_in_heap(heap, key)
                };
                if exists {
                    let est = dreamvm_core_heap::ets_full::estimate_ets_term_bytes(heap, pair.1);
                    let ok = dreamvm_core_heap::quota::with_current_isolate_quota(|acct| {
                        acct.enforce_ets_bytes(est)
                    })
                    .unwrap_or(true);
                    if !ok {
                        return Err(HeapErr::SystemLimit);
                    }
                }
            }
            let _lock = self.mutation_read_via(via_name)?;
            return match self.table.update_element_in_heap(heap, key, &[pair]) {
                Ok(found) => Ok(found),
                Err(HeapErr::BadArg) => {
                    set_ets_cause("position");
                    Err(HeapErr::BadArg)
                }
                Err(e) => Err(e),
            };
        }

        // OTP `ets:update_element/3` returns `false` immediately if `key` is absent.
        let Some(existing_row) = ({
            let _lock = self.mutation_read_via(via_name)?;
            lookup_first_row_in_heap(&self.table, heap, key)
        }) else {
            return Ok(false);
        };
        let target_arity = tuple_arity_in_heap(heap, existing_row)?;
        let updates =
            parse_element_updates_against_arity(heap, spec, self.keypos_1based, target_arity)?;
        if dreamvm_core_heap::quota::has_active_isolate_quota() {
            let est = updates.iter().fold(0usize, |acc, &(_, v)| {
                acc.saturating_add(dreamvm_core_heap::ets_full::estimate_ets_term_bytes(
                    heap, v,
                ))
            });
            let ok = dreamvm_core_heap::quota::with_current_isolate_quota(|acct| {
                acct.enforce_ets_bytes(est)
            })
            .unwrap_or(true);
            if !ok {
                return Err(HeapErr::SystemLimit);
            }
        }
        let _lock = self.mutation_read_via(via_name)?;
        match self.table.update_element_in_heap(heap, key, &updates) {
            Ok(found) => Ok(found),
            Err(HeapErr::BadArg) => {
                set_ets_cause("position");
                Err(HeapErr::BadArg)
            }
            Err(e) => Err(e),
        }
    }

    /// `ets:update_counter/3,4`.
    ///
    /// `via_name` is the name atom the call addressed the table by (`None` when it
    /// used a table id). It is validated together with the access check once the
    /// operation holds the table lock, as OTP's `db_get_table` does, so a rename that
    /// retired the name fails the call with `badarg` instead of reaching the table.
    ///
    /// # Errors
    /// Returns `HeapErr::BadArg` on denied write access, `bag`/`duplicate_bag`, missing key (without valid default),
    /// non-integer target field, or invalid counter op.
    #[inline]
    pub fn update_counter_in_heap(
        &self,
        heap: &mut HeapMut<'_>,
        caller: RawWord,
        via_name: Option<u32>,
        key: RawWord,
        op_arg: RawWord,
        default_tuple: Option<RawWord>,
    ) -> Result<RawWord, HeapErr> {
        if !self.can_write(caller) {
            set_ets_cause("access");
            return Err(HeapErr::BadArg);
        }
        if let Some(def_row) = default_tuple
            && validate_tuple_arity(heap, def_row, self.keypos_1based).is_err()
        {
            set_ets_cause("default");
            return Err(HeapErr::BadArg);
        }
        if self.table_type.is_bag() {
            set_ets_cause("table_type");
            return Err(HeapErr::BadArg);
        }
        let default_pos = self.keypos_1based.saturating_add(1);
        if default_tuple.is_none()
            && !op_arg.is_nil()
            && heap.object_tail(op_arg, TAG_CONS).is_none()
            && let Some(op) =
                try_parse_fast_counter_op(heap, op_arg, self.keypos_1based, default_pos)
        {
            let _lock = self.mutation_read_via(via_name)?;
            return match self.table.update_counter_in_heap(heap, key, op) {
                Ok(val) => Ok(val),
                Err(HeapErr::BadArg) => {
                    self.classify_counter_storage_err(heap, key, op_arg, false);
                    Err(HeapErr::BadArg)
                }
                Err(e) => Err(e),
            };
        }

        if let Some(def_row) = default_tuple {
            let (ops, is_list) =
                parse_counter_ops_syntax(heap, op_arg, self.keypos_1based, default_pos)?;
            let patched = patch_default_tuple_key(heap, def_row, self.keypos_1based, key)?;
            // Run isolate quota reservation outside `mutation_read()` so synchronous
            // audit hooks may inspect or mutate ETS tables without deadlocking.
            let _quota_res = if dreamvm_core_heap::quota::has_active_isolate_quota() {
                let exists = {
                    let _lock = self.mutation_read_via(via_name)?;
                    self.table.member_in_heap(heap, key)
                };
                if !exists {
                    let est = dreamvm_core_heap::ets_full::estimate_ets_term_bytes(heap, patched);
                    let res = dreamvm_core_heap::quota::with_current_isolate_quota(|acct| {
                        acct.try_reserve_ets_bytes(est)
                    });
                    if let Some(None) = res {
                        return Err(HeapErr::SystemLimit);
                    }
                    res.flatten()
                } else {
                    None
                }
            } else {
                None
            };
            let _lock = self.mutation_read_via(via_name)?;
            let vals = match self
                .table
                .update_counter_with_default_in_heap(heap, key, &ops, patched)
            {
                Ok(v) => v,
                Err(HeapErr::BadArg) => {
                    let row_for_cause =
                        lookup_first_row_in_heap(&self.table, heap, key).unwrap_or(def_row);
                    let _ = parse_counter_ops_against_row(
                        heap,
                        op_arg,
                        self.keypos_1based,
                        default_pos,
                        row_for_cause,
                    );
                    return Err(HeapErr::BadArg);
                }
                Err(e) => return Err(e),
            };
            return if is_list {
                let mut acc = RawWord::nil();
                for v in vals.into_iter().rev() {
                    acc = heap.alloc_cons(v, acc);
                }
                Ok(acc)
            } else {
                vals.into_iter().next().ok_or(HeapErr::BadArg)
            };
        }

        let _lock = self.mutation_read_via(via_name)?;
        let Some(existing_row) = lookup_first_row_in_heap(&self.table, heap, key) else {
            set_ets_cause("badkey");
            return Err(HeapErr::BadArg);
        };
        let (ops, is_list) = parse_counter_ops_against_row(
            heap,
            op_arg,
            self.keypos_1based,
            default_pos,
            existing_row,
        )?;
        self.apply_parsed_counter_ops(heap, key, op_arg, &ops, is_list, false)
    }

    #[cold]
    #[inline(never)]
    fn classify_counter_storage_err(
        &self,
        heap: &mut HeapMut<'_>,
        key: RawWord,
        op_arg: RawWord,
        has_default: bool,
    ) {
        let Some(row) = lookup_first_row_in_heap(&self.table, heap, key) else {
            if !has_default {
                set_ets_cause("badkey");
            }
            return;
        };
        let default_pos = self.keypos_1based.saturating_add(1);
        let _ = parse_counter_ops_against_row(heap, op_arg, self.keypos_1based, default_pos, row);
    }

    fn apply_parsed_counter_ops(
        &self,
        heap: &mut HeapMut<'_>,
        key: RawWord,
        op_arg: RawWord,
        ops: &[CounterOp],
        is_list: bool,
        has_default: bool,
    ) -> Result<RawWord, HeapErr> {
        if is_list {
            if ops.is_empty() {
                return if self.table.member_in_heap(heap, key) {
                    Ok(RawWord::nil())
                } else {
                    if !has_default {
                        set_ets_cause("badkey");
                    }
                    Err(HeapErr::BadArg)
                };
            }
            let vals = match self.table.update_counter_many_in_heap(heap, key, ops) {
                Ok(v) => v,
                Err(HeapErr::BadArg) => {
                    self.classify_counter_storage_err(heap, key, op_arg, has_default);
                    return Err(HeapErr::BadArg);
                }
                Err(e) => return Err(e),
            };
            let mut acc = RawWord::nil();
            for v in vals.into_iter().rev() {
                acc = heap.alloc_cons(v, acc);
            }
            Ok(acc)
        } else {
            let first = ops.first().copied().ok_or(HeapErr::BadArg)?;
            match self.table.update_counter_in_heap(heap, key, first) {
                Ok(v) => Ok(v),
                Err(HeapErr::BadArg) => {
                    self.classify_counter_storage_err(heap, key, op_arg, has_default);
                    Err(HeapErr::BadArg)
                }
                Err(e) => Err(e),
            }
        }
    }

    /// `ets:select/2`.
    ///
    /// # Errors
    /// Returns `HeapErr::BadArg` on denied read access or invalid match specification.
    #[inline]
    pub fn select_in_heap(
        &self,
        heap: &mut HeapMut<'_>,
        atoms: &AtomTable,
        caller: RawWord,
        via_name: Option<u32>,
        ms_word: RawWord,
    ) -> Result<RawWord, HeapErr> {
        if !self.can_read(caller) {
            set_ets_cause("access");
            return Err(HeapErr::BadArg);
        }
        let (ms, cached_heads) = self.compile_or_cached_ms(heap, atoms, ms_word)?;
        let owned_heads;
        let heads: &[RawWord] = match &cached_heads {
            Some(h) => h,
            None => {
                owned_heads = ms_heads(heap, ms_word);
                &owned_heads
            }
        };
        self.select_all(heap, atoms, caller, via_name, &ms, heads, false)
    }

    /// `ets:select_reverse/2`.
    ///
    /// # Errors
    /// Returns `HeapErr::BadArg` on denied read access or invalid match specification.
    #[inline]
    pub fn select_reverse_in_heap(
        &self,
        heap: &mut HeapMut<'_>,
        atoms: &AtomTable,
        caller: RawWord,
        via_name: Option<u32>,
        ms_word: RawWord,
    ) -> Result<RawWord, HeapErr> {
        if !self.can_read(caller) {
            set_ets_cause("access");
            return Err(HeapErr::BadArg);
        }
        let (ms, cached_heads) = self.compile_or_cached_ms(heap, atoms, ms_word)?;
        let owned_heads;
        let heads: &[RawWord] = match &cached_heads {
            Some(h) => h,
            None => {
                owned_heads = ms_heads(heap, ms_word);
                &owned_heads
            }
        };
        self.select_all(heap, atoms, caller, via_name, &ms, heads, true)
    }

    /// `ets:select_count/2`.
    ///
    /// # Errors
    /// Returns `HeapErr::BadArg` on denied read access or invalid match specification.
    #[inline]
    pub fn select_count_in_heap(
        &self,
        heap: &mut HeapMut<'_>,
        atoms: &AtomTable,
        caller: RawWord,
        via_name: Option<u32>,
        ms_word: RawWord,
    ) -> Result<usize, HeapErr> {
        if !self.can_read(caller) {
            set_ets_cause("access");
            return Err(HeapErr::BadArg);
        }
        let (ms, cached_heads) = self.compile_or_cached_ms(heap, atoms, ms_word)?;
        let owned_heads;
        let heads: &[RawWord] = match &cached_heads {
            Some(h) => h,
            None => {
                owned_heads = ms_heads(heap, ms_word);
                &owned_heads
            }
        };
        let host = self.process(caller, atoms);
        let _lock = self.mutation_read_via(via_name)?;
        let mut got = 0;
        if self.ordered_select_by_key(heap, atoms, &host, &ms, heads, false, None, &mut got)? {
            return Ok(got);
        }
        Ok(self.table.select_count(&ms, &host))
    }

    /// `ets:select_delete/2` and `ets:internal_select_delete/2`.
    ///
    /// # Errors
    /// Returns `HeapErr::BadArg` on denied write access or invalid match specification.
    #[inline]
    pub fn select_delete_in_heap(
        &self,
        heap: &mut HeapMut<'_>,
        atoms: &AtomTable,
        caller: RawWord,
        via_name: Option<u32>,
        ms_word: RawWord,
    ) -> Result<usize, HeapErr> {
        if !self.can_write(caller) {
            set_ets_cause("access");
            return Err(HeapErr::BadArg);
        }
        let (ms, _) = self.compile_or_cached_ms(heap, atoms, ms_word)?;
        let _lock = self.mutation_read_via(via_name)?;
        Ok(self.table.select_delete(&ms, &self.process(caller, atoms)))
    }

    /// `ets:select_replace/2` — atomic match-and-replace preserving the key at `keypos_1based`.
    ///
    /// # Errors
    /// Returns `HeapErr::BadArg` on denied write access, `bag` table type, invalid match spec,
    /// static key-change violation, or non-tuple / short replacement body result.
    #[inline]
    pub fn select_replace_in_heap(
        &self,
        heap: &mut HeapMut<'_>,
        atoms: &AtomTable,
        caller: RawWord,
        via_name: Option<u32>,
        ms_word: RawWord,
    ) -> Result<usize, HeapErr> {
        if !self.can_write(caller) {
            set_ets_cause("access");
            return Err(HeapErr::BadArg);
        }
        if self.table_type == TableType::Bag {
            set_ets_cause("table_type");
            return Err(HeapErr::BadArg);
        }
        if ms_word.is_nil() {
            return Ok(0);
        }
        validate_select_replace_keeps_key(heap, atoms, self.keypos_1based, ms_word)?;
        let ms = CompiledMatchSpec::compile_from_heap(heap, atoms, ms_word)?;

        let _lock = self.mutation_write_via(via_name)?;
        if self.table.is_empty() {
            return Ok(0);
        }

        if self.table_type != TableType::DuplicateBag {
            let new_list = self
                .table
                .select_in_heap(heap, &ms, &self.process(caller, atoms));
            let new_rows = collect_validated_tuple_list(heap, new_list, self.keypos_1based)?;
            let count = new_rows.len();
            for row in new_rows {
                self.table.insert_in_heap(heap, row)?;
            }
            return Ok(count);
        }

        let pair_ms_word = build_select_replace_pair_ms(heap, atoms, ms_word)?;
        let pair_ms = CompiledMatchSpec::compile_from_heap(heap, atoms, pair_ms_word)?;
        let matched_pairs_list =
            self.table
                .select_in_heap(heap, &pair_ms, &self.process(caller, atoms));
        let pairs = collect_proper_list(heap, matched_pairs_list)?;
        if pairs.is_empty() {
            return Ok(0);
        }

        let mut matched: Vec<(RawWord, RawWord, bool)> = Vec::with_capacity(pairs.len());
        let mut unique_keys: Vec<RawWord> = Vec::new();
        for pair_w in pairs {
            let tail = heap.object_tail(pair_w, TAG_TUPLE).ok_or(HeapErr::BadArg)?;
            let orig_row = *tail.get(1).ok_or(HeapErr::BadArg)?;
            let new_row = *tail.get(2).ok_or(HeapErr::BadArg)?;
            validate_tuple_arity(heap, new_row, self.keypos_1based)?;
            let key = tuple_element_1based(heap, orig_row, self.keypos_1based)?;
            if !unique_keys
                .iter()
                .any(|&existing| beam_eq_exact_in_heap(heap, Some(atoms), existing, key))
            {
                unique_keys.push(key);
            }
            matched.push((orig_row, new_row, false));
        }

        let mut replaced = 0usize;
        for key in unique_keys {
            let all_list = self.table.take_in_heap(heap, key);
            let all_rows = collect_proper_list(heap, all_list)?;
            for orig in all_rows {
                let mut replacement = orig;
                let mut did_replace = false;
                for (m_orig, m_new, used) in &mut matched {
                    if !*used && beam_eq_exact_in_heap(heap, Some(atoms), orig, *m_orig) {
                        *used = true;
                        replacement = *m_new;
                        did_replace = true;
                        break;
                    }
                }
                self.table.insert_in_heap(heap, replacement)?;
                if did_replace {
                    replaced += 1;
                }
            }
        }
        Ok(replaced)
    }

    /// `ets:match/2`.
    ///
    /// # Errors
    /// Returns `HeapErr::BadArg` on denied read access or invalid pattern.
    #[inline]
    pub fn match_in_heap(
        &self,
        heap: &mut HeapMut<'_>,
        atoms: &AtomTable,
        caller: RawWord,
        via_name: Option<u32>,
        pattern: RawWord,
    ) -> Result<RawWord, HeapErr> {
        if !self.can_read(caller) {
            set_ets_cause("access");
            return Err(HeapErr::BadArg);
        }
        let ms = compile_pattern_ms(heap, atoms, pattern, "$$")?;
        self.select_all(heap, atoms, caller, via_name, &ms, &[pattern], false)
    }

    /// `ets:match_object/2`.
    ///
    /// # Errors
    /// Returns `HeapErr::BadArg` on denied read access or invalid pattern.
    #[inline]
    pub fn match_object_in_heap(
        &self,
        heap: &mut HeapMut<'_>,
        atoms: &AtomTable,
        caller: RawWord,
        via_name: Option<u32>,
        pattern: RawWord,
    ) -> Result<RawWord, HeapErr> {
        if !self.can_read(caller) {
            set_ets_cause("access");
            return Err(HeapErr::BadArg);
        }
        let ms = CompiledMatchSpec::compile_match_object_from_heap(heap, atoms, pattern)?;
        self.select_all(heap, atoms, caller, via_name, &ms, &[pattern], false)
    }

    /// `db_select_tree_common` or a whole-table select: every match of `ms`, whose
    /// match heads are `heads`, in key order, or descending for `reverse` over an
    /// ordered table.
    #[allow(clippy::too_many_arguments)]
    fn select_all(
        &self,
        heap: &mut HeapMut<'_>,
        atoms: &AtomTable,
        caller: RawWord,
        via_name: Option<u32>,
        ms: &CompiledMatchSpec,
        heads: &[RawWord],
        reverse: bool,
    ) -> Result<RawWord, HeapErr> {
        let host = self.process(caller, atoms);
        let _lock = self.mutation_read_via(via_name)?;
        let mut found = Vec::new();
        let mut got = 0;
        if self.ordered_select_by_key(
            heap,
            atoms,
            &host,
            ms,
            heads,
            reverse,
            Some(&mut found),
            &mut got,
        )? {
            return Ok(list_from_slice(heap, &found));
        }
        let list = self.table.select_in_heap(heap, ms, &host);
        if reverse && self.table_type == TableType::OrderedSet {
            reverse_cons_list(heap, list)
        } else {
            Ok(list)
        }
    }

    /// Full select over an `ordered_set` whose match heads bound its keys,
    /// returning `false` when the heads leave the keys unbound.
    #[allow(clippy::too_many_arguments)]
    fn ordered_select_by_key(
        &self,
        heap: &mut HeapMut<'_>,
        atoms: &AtomTable,
        host: &LocalProcess,
        ms: &CompiledMatchSpec,
        heads: &[RawWord],
        reverse: bool,
        found: Option<&mut Vec<RawWord>>,
        got: &mut usize,
    ) -> Result<bool, HeapErr> {
        if self.table_type != TableType::OrderedSet {
            return Ok(false);
        }
        let (from, end) = match ordered_key_bounds(heap, atoms, heads, self.keypos_1based) {
            KeyBounds::Unbound => return Ok(false),
            KeyBounds::Impossible => return Ok(true),
            KeyBounds::Bound(key) => {
                self.table
                    .ordered_select_key(heap, ms, host, key, found, got)?;
                return Ok(true);
            }
            KeyBounds::Partly { least, most } if reverse => (most, least),
            KeyBounds::Partly { least, most } => (least, most),
        };
        let _ = self.table.ordered_select_walk(
            heap,
            ms,
            host,
            WalkFrom::PartlyBound(from),
            reverse,
            Some(end),
            0,
            usize::MAX,
            found,
            got,
        )?;
        Ok(true)
    }

    /// `ets:match_delete/2`.
    ///
    /// # Errors
    /// Returns `HeapErr::BadArg` on denied write access or invalid pattern.
    #[inline]
    pub fn match_delete_in_heap(
        &self,
        heap: &mut HeapMut<'_>,
        atoms: &AtomTable,
        caller: RawWord,
        via_name: Option<u32>,
        pattern: RawWord,
    ) -> Result<(), HeapErr> {
        if !self.can_write(caller) {
            set_ets_cause("access");
            return Err(HeapErr::BadArg);
        }
        let ms_word = {
            let true_atom = RawWord::atom(ATOM_TRUE);
            let body = heap.alloc_cons(true_atom, RawWord::nil());
            let clause = heap.alloc_tuple(&[pattern, RawWord::nil(), body]);
            heap.alloc_cons(clause, RawWord::nil())
        };
        let ms = CompiledMatchSpec::compile_from_heap(heap, atoms, ms_word)?;
        let _lock = self.mutation_read_via(via_name)?;
        let _ = self.table.select_delete(&ms, &self.process(caller, atoms));
        Ok(())
    }

    /// `ets:first/1`.
    ///
    /// # Errors
    /// Returns `HeapErr::BadArg` on denied read access.
    #[inline]
    pub fn first_in_heap(
        &self,
        heap: &mut HeapMut<'_>,
        atoms: &AtomTable,
        caller: RawWord,
        via_name: Option<u32>,
    ) -> Result<RawWord, HeapErr> {
        if !self.can_read(caller) {
            set_ets_cause("access");
            return Err(HeapErr::BadArg);
        }
        let _lock = self.mutation_read_via(via_name)?;
        Ok(self
            .table
            .first_in_heap(heap)
            .unwrap_or_else(|| end_of_table_word(atoms)))
    }

    /// `ets:last/1`.
    ///
    /// # Errors
    /// Returns `HeapErr::BadArg` on denied read access.
    #[inline]
    pub fn last_in_heap(
        &self,
        heap: &mut HeapMut<'_>,
        atoms: &AtomTable,
        caller: RawWord,
        via_name: Option<u32>,
    ) -> Result<RawWord, HeapErr> {
        if !self.can_read(caller) {
            set_ets_cause("access");
            return Err(HeapErr::BadArg);
        }
        let _lock = self.mutation_read_via(via_name)?;
        Ok(self
            .table
            .last_in_heap(heap)
            .unwrap_or_else(|| end_of_table_word(atoms)))
    }

    /// `ets:next/2`.
    ///
    /// # Errors
    /// Returns `HeapErr::BadArg` on denied read access or missing hash key.
    #[inline]
    pub fn next_in_heap(
        &self,
        heap: &mut HeapMut<'_>,
        atoms: &AtomTable,
        caller: RawWord,
        via_name: Option<u32>,
        key: RawWord,
    ) -> Result<RawWord, HeapErr> {
        if !self.can_read(caller) {
            set_ets_cause("access");
            return Err(HeapErr::BadArg);
        }
        let _lock = self.mutation_read_via(via_name)?;
        match self.table.next_in_heap(heap, key)? {
            Some(k) => Ok(k),
            None => Ok(end_of_table_word(atoms)),
        }
    }

    /// `ets:prev/2`.
    ///
    /// # Errors
    /// Returns `HeapErr::BadArg` on denied read access or missing hash key.
    #[inline]
    pub fn prev_in_heap(
        &self,
        heap: &mut HeapMut<'_>,
        atoms: &AtomTable,
        caller: RawWord,
        via_name: Option<u32>,
        key: RawWord,
    ) -> Result<RawWord, HeapErr> {
        if !self.can_read(caller) {
            set_ets_cause("access");
            return Err(HeapErr::BadArg);
        }
        let _lock = self.mutation_read_via(via_name)?;
        match self.table.prev_in_heap(heap, key)? {
            Some(k) => Ok(k),
            None => Ok(end_of_table_word(atoms)),
        }
    }

    /// `ets:first_lookup/1`.
    ///
    /// # Errors
    /// Returns `HeapErr::BadArg` on denied read access.
    #[inline]
    pub fn first_lookup_in_heap(
        &self,
        heap: &mut HeapMut<'_>,
        atoms: &AtomTable,
        caller: RawWord,
        via_name: Option<u32>,
    ) -> Result<RawWord, HeapErr> {
        if !self.can_read(caller) {
            set_ets_cause("access");
            return Err(HeapErr::BadArg);
        }
        let _lock = self.mutation_read_via(via_name)?;
        match self.table.first_in_heap(heap) {
            Some(key_w) => {
                let objs = self.table.lookup_in_heap(heap, key_w);
                Ok(heap.alloc_tuple2(key_w, objs))
            }
            None => Ok(end_of_table_word(atoms)),
        }
    }

    /// `ets:last_lookup/1`.
    ///
    /// # Errors
    /// Returns `HeapErr::BadArg` on denied read access.
    #[inline]
    pub fn last_lookup_in_heap(
        &self,
        heap: &mut HeapMut<'_>,
        atoms: &AtomTable,
        caller: RawWord,
        via_name: Option<u32>,
    ) -> Result<RawWord, HeapErr> {
        if !self.can_read(caller) {
            set_ets_cause("access");
            return Err(HeapErr::BadArg);
        }
        let _lock = self.mutation_read_via(via_name)?;
        match self.table.last_in_heap(heap) {
            Some(key_w) => {
                let objs = self.table.lookup_in_heap(heap, key_w);
                Ok(heap.alloc_tuple2(key_w, objs))
            }
            None => Ok(end_of_table_word(atoms)),
        }
    }

    /// `ets:next_lookup/2`.
    ///
    /// # Errors
    /// Returns `HeapErr::BadArg` on denied read access or missing hash key.
    #[inline]
    pub fn next_lookup_in_heap(
        &self,
        heap: &mut HeapMut<'_>,
        atoms: &AtomTable,
        caller: RawWord,
        via_name: Option<u32>,
        key: RawWord,
    ) -> Result<RawWord, HeapErr> {
        if !self.can_read(caller) {
            set_ets_cause("access");
            return Err(HeapErr::BadArg);
        }
        let _lock = self.mutation_read_via(via_name)?;
        match self.table.next_in_heap(heap, key)? {
            Some(key_w) => {
                let objs = self.table.lookup_in_heap(heap, key_w);
                Ok(heap.alloc_tuple2(key_w, objs))
            }
            None => Ok(end_of_table_word(atoms)),
        }
    }

    /// `ets:prev_lookup/2`.
    ///
    /// # Errors
    /// Returns `HeapErr::BadArg` on denied read access or missing hash key.
    #[inline]
    pub fn prev_lookup_in_heap(
        &self,
        heap: &mut HeapMut<'_>,
        atoms: &AtomTable,
        caller: RawWord,
        via_name: Option<u32>,
        key: RawWord,
    ) -> Result<RawWord, HeapErr> {
        if !self.can_read(caller) {
            set_ets_cause("access");
            return Err(HeapErr::BadArg);
        }
        let _lock = self.mutation_read_via(via_name)?;
        match self.table.prev_in_heap(heap, key)? {
            Some(key_w) => {
                let objs = self.table.lookup_in_heap(heap, key_w);
                Ok(heap.alloc_tuple2(key_w, objs))
            }
            None => Ok(end_of_table_word(atoms)),
        }
    }

    /// `ets:slot/2` — returns bucket/rank rows, `'$end_of_table'` at the exact terminal
    /// coordinate, and `HeapErr::BadArg` past the terminal coordinate.
    ///
    /// # Errors
    /// Returns `HeapErr::BadArg` on denied read access or `pos_0based` past the terminal slot.
    #[inline]
    pub fn slot_in_heap(
        &self,
        heap: &mut HeapMut<'_>,
        atoms: &AtomTable,
        caller: RawWord,
        via_name: Option<u32>,
        pos_0based: usize,
    ) -> Result<RawWord, HeapErr> {
        if !self.can_read(caller) {
            set_ets_cause("access");
            return Err(HeapErr::BadArg);
        }
        let _lock = self.mutation_read_via(via_name)?;
        if let Some(rows) = self.table.slot_in_heap(heap, pos_0based) {
            return Ok(rows);
        }
        // `db_slot_hash` and `db_slot_tree`: the slot just past the last ends the table.
        if pos_0based == self.table.slot_count() {
            Ok(end_of_table_word(atoms))
        } else {
            Err(HeapErr::BadArg)
        }
    }

    /// `ets:tab2list/1`.
    ///
    /// # Errors
    /// Returns `HeapErr::BadArg` on denied read access.
    #[inline]
    pub fn tab2list_in_heap(
        &self,
        heap: &mut HeapMut<'_>,
        caller: RawWord,
        via_name: Option<u32>,
    ) -> Result<RawWord, HeapErr> {
        if !self.can_read(caller) {
            set_ets_cause("access");
            return Err(HeapErr::BadArg);
        }
        let _lock = self.mutation_read_via(via_name)?;
        Ok(self.table.tab2list_in_heap(heap))
    }

    /// Materializes `ets:info(T)` 15-field property list in OTP order.
    pub fn info_all_in_heap(&self, heap: &mut HeapMut<'_>, atoms: &AtomTable) -> RawWord {
        const ITEMS: [&str; 15] = [
            "id",
            "decentralized_counters",
            "read_concurrency",
            "write_concurrency",
            "compressed",
            "memory",
            "owner",
            "heir",
            "name",
            "size",
            "node",
            "named_table",
            "type",
            "keypos",
            "protection",
        ];
        let mut acc = RawWord::nil();
        for &item in ITEMS.iter().rev() {
            if let Some(val) = self.info_item_in_heap(heap, atoms, item) {
                let k_w = RawWord::atom(atoms.intern(item));
                let pair = heap.alloc_tuple2(k_w, val);
                acc = heap.alloc_cons(pair, acc);
            }
        }
        acc
    }

    /// Materializes one `ets:info(T, Item)` value, or `None` if `item_name` is unrecognized.
    pub fn info_item_in_heap(
        &self,
        heap: &mut HeapMut<'_>,
        atoms: &AtomTable,
        item_name: &str,
    ) -> Option<RawWord> {
        match item_name {
            "id" => Some(heap.alloc_local_ref(self.tid_ref_id)),
            "name" => Some(RawWord::atom(self.name_atom())),
            "named_table" => Some(bool_atom(self.named_table)),
            "type" => {
                let t = match self.table_type {
                    TableType::Set => "set",
                    TableType::OrderedSet => "ordered_set",
                    TableType::Bag => "bag",
                    TableType::DuplicateBag => "duplicate_bag",
                };
                Some(RawWord::atom(atoms.intern(t)))
            }
            "keypos" => Some(from_u64(heap, self.keypos_1based as u64)),
            "protection" => {
                let p = match self.access() {
                    AccessMode::Public => "public",
                    AccessMode::Protected => "protected",
                    AccessMode::Private => "private",
                };
                Some(RawWord::atom(atoms.intern(p)))
            }
            "owner" => Some(self.owner_pid()),
            "heir" => Some(match self.heir_pid() {
                Some(pid) => pid,
                None => RawWord::atom(atoms.intern("none")),
            }),
            "node" => Some(RawWord::atom(resolve_local_node_atom(atoms))),
            "size" => Some(from_u64(heap, self.len() as u64)),
            "memory" => Some(from_u64(heap, self.memory_words())),
            "compressed" => Some(bool_atom(self.compressed)),
            "read_concurrency" => Some(bool_atom(self.read_concurrency)),
            "decentralized_counters" => Some(bool_atom(self.decentralized_counters)),
            "write_concurrency" => Some(match self.write_concurrency {
                WriteConcurrency::Off => RawWord::atom(ATOM_FALSE),
                WriteConcurrency::On => RawWord::atom(ATOM_TRUE),
                WriteConcurrency::Auto => RawWord::atom(atoms.intern("auto")),
                WriteConcurrency::ExplicitLocks(n) => {
                    let k = RawWord::atom(atoms.intern("debug_hash_fixed_number_of_locks"));
                    let v = from_u64(heap, u64::from(n));
                    heap.alloc_tuple2(k, v)
                }
            }),
            "fixed" => Some(bool_atom(self.is_fixed())),
            "safe_fixed" => {
                let guard = self
                    .fixation
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if guard.total == 0 {
                    Some(RawWord::atom(ATOM_FALSE))
                } else {
                    let micros = guard.first_fix_unix_micros.unwrap_or(0);
                    let total_secs = micros / 1_000_000;
                    let mega = from_u64(heap, total_secs / 1_000_000);
                    let sec = from_u64(heap, total_secs % 1_000_000);
                    let usec = from_u64(heap, micros % 1_000_000);
                    let ts = heap.alloc_tuple(&[mega, sec, usec]);
                    let mut list = RawWord::nil();
                    for &(pid, cnt) in guard.processes.iter().rev() {
                        let cnt_w = from_u64(heap, cnt as u64);
                        let pair = heap.alloc_tuple2(pid, cnt_w);
                        list = heap.alloc_cons(pair, list);
                    }
                    Some(heap.alloc_tuple2(ts, list))
                }
            }
            "safe_fixed_monotonic_time" => {
                let guard = self
                    .fixation
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if guard.total == 0 {
                    Some(RawWord::atom(ATOM_FALSE))
                } else {
                    let mono = guard.first_fix_monotonic_nanos.unwrap_or(0);
                    let mono_w = dreamvm_core_heap::bigint::from_i64(heap, mono);
                    let mut list = RawWord::nil();
                    for &(pid, cnt) in guard.processes.iter().rev() {
                        let cnt_w = from_u64(heap, cnt as u64);
                        let pair = heap.alloc_tuple2(pid, cnt_w);
                        list = heap.alloc_cons(pair, list);
                    }
                    Some(heap.alloc_tuple2(mono_w, list))
                }
            }
            "binary" => {
                let infos = {
                    let _lock = self.mutation_read();
                    self.table.binary_infos()
                };
                Some(binary_info_list(heap, infos))
            }
            "stats" => {
                if self.table_type == TableType::OrderedSet {
                    Some(RawWord::atom(ATOM_FALSE))
                } else {
                    // Keeps OTP's eight-element shape. DREAM's hash storage has
                    // no OTP chain table, so the slot count, chain averages,
                    // deviations and chain bounds are nominal figures; only the
                    // kept-object count and lock count describe this table.
                    // Chains hold the objects kept by a fixation as well.
                    let (kept, len, lock_count) = {
                        let _lock = self.mutation_read();
                        (self.table.kept(), self.table.len(), self.table.lock_count())
                    };
                    let count = len + kept;
                    let active_slots = from_u64(heap, 256);
                    let avg = heap.alloc_float(count as f64 / 256.0);
                    let real_dev = heap.alloc_float(0.0);
                    let exp_dev = heap.alloc_float(0.0);
                    let min_w = from_u64(heap, if count == 0 { 0 } else { 1 });
                    let max_w = from_u64(heap, if count == 0 { 0 } else { 1 });
                    let kept_w = from_u64(heap, kept as u64);
                    let locks_w = from_u64(heap, lock_count as u64);
                    Some(heap.alloc_tuple(&[
                        active_slots,
                        avg,
                        real_dev,
                        exp_dev,
                        min_w,
                        max_w,
                        kept_w,
                        locks_w,
                    ]))
                }
            }
            _ => None,
        }
    }
}

// ============================================================================
// CoreEtsRegistry
// ============================================================================

/// Words of an `ordered_set` select page that outlive a round, held in the roots
/// of the yielding call so a collection between rounds updates them.
const PAGE_LAST: usize = 0;
const PAGE_END: usize = 1;
const PAGE_TID: usize = 2;
const PAGE_MS_REF: usize = 3;
/// The page's results so far, in the order the scan found them, follow the above.
const PAGE_ACC: usize = 4;

/// Objects one round of an `ordered_set` select evaluates at most
/// (`db_select_tree`'s `1000` iterations).
const SELECT_ROUND: usize = 1_000;

/// An `ordered_set` select page between rounds (`db_select_chunk_tree_common`,
/// `db_select_continue_tree_common`).
///
/// A round walks up to `SELECT_ROUND` objects after the cursor key and appends
/// its matches to the page's results in the call's roots, so earlier rounds are
/// never copied again. The scan is the work of a [`CoreYieldingBif`]: one round
/// per slice, billed by the objects evaluated, as OTP bumps reductions by the
/// iterations it ran before trapping to `ets:select/1`.
pub struct OrderedPage {
    table: Arc<CoreEtsTable>,
    via_name: Option<u32>,
    caller: RawWord,
    ms: Arc<CompiledMatchSpec>,
    cold: SharedColdResourceTable,
    chunk: usize,
    reverse: bool,
    got: usize,
}

enum PageStep {
    More,
    Done(RawWord),
}

/// The outcome of starting or resuming a select page.
pub enum SelectPage {
    /// The page is complete.
    Done(RawWord),
    /// The page completed on its first ordered round with `visited` work billed.
    DoneCharged(RawWord, u32),
    /// The scan needs more rounds.
    Paused(PausedSelect),
}

/// A select page after its first round, ready to continue as a yielding BIF.
pub struct PausedSelect {
    page: OrderedPage,
    roots: ProcWordVec,
    visited: u32,
}

impl SelectPage {
    /// Runs the page to completion within this call.
    ///
    /// # Errors
    /// The errors of the rounds still to run.
    pub fn finish(self, heap: &mut HeapMut<'_>, atoms: &AtomTable) -> Result<RawWord, HeapErr> {
        match self {
            Self::Done(result) | Self::DoneCharged(result, _) => Ok(result),
            Self::Paused(PausedSelect {
                mut page,
                mut roots,
                ..
            }) => loop {
                if let (PageStep::Done(result), _) = page.round(heap, atoms, &mut roots, None)? {
                    return Ok(result);
                }
            },
        }
    }

    /// The BIF outcome for this page: its result, or the scan handed to the
    /// scheduler after billing the rounds already run.
    pub fn into_bif_ret<'call>(self, ctx: &mut BifCtx<'_>) -> BifRet<'call> {
        match self {
            Self::Done(result) => BifRet::ok(BifVal::from_raw_unchecked_call(BIF_RAW, result)),
            Self::DoneCharged(result, visited) => {
                ctx.charge_work(visited);
                BifRet::ok(BifVal::from_raw_unchecked_call(BIF_RAW, result))
            }
            Self::Paused(paused) => {
                ctx.charge_work(paused.visited);
                yield_core_bif(Box::new(paused.page), paused.roots)
            }
        }
    }
}

impl OrderedPage {
    fn new_roots(tid: RawWord, end: RawWord, ms_ref: RawWord) -> ProcWordVec {
        let mut roots = ProcWordVec::with_capacity_in(PAGE_ACC + 16, OriginAlloc::new());
        roots.extend_from_slice(&[RawWord::nil(), end, tid, ms_ref]);
        roots
    }

    /// Runs the first round, or resumes after the cursor key in `roots`.
    fn advance(
        mut self,
        heap: &mut HeapMut<'_>,
        atoms: &AtomTable,
        mut roots: ProcWordVec,
        start: Option<(WalkFrom, Option<RawWord>)>,
    ) -> Result<SelectPage, HeapErr> {
        let (step, visited) = self.round(heap, atoms, &mut roots, start)?;
        Ok(match step {
            PageStep::Done(result) => SelectPage::DoneCharged(result, visited),
            PageStep::More => SelectPage::Paused(PausedSelect {
                page: self,
                roots,
                visited,
            }),
        })
    }

    /// One round: walks up to [`SELECT_ROUND`] objects and either ends the page
    /// or leaves the cursor key in `roots` for the next. `start` carries the
    /// first round's origin and end bound; later rounds resume after the cursor
    /// key and check the page's end condition between rounds. Also returns the
    /// objects evaluated.
    fn round(
        &mut self,
        heap: &mut HeapMut<'_>,
        atoms: &AtomTable,
        roots: &mut ProcWordVec,
        start: Option<(WalkFrom, Option<RawWord>)>,
    ) -> Result<(PageStep, u32), HeapErr> {
        if !self.table.alive_in_registry.load(AtomicOrdering::Acquire) {
            set_ets_cause("id");
            return Err(HeapErr::BadArg);
        }
        let backward = self.reverse == (self.chunk > 0);
        let first = start.is_some();
        let (from, end) = start.unwrap_or_else(|| (WalkFrom::After(roots[PAGE_LAST]), None));
        let host = self.table.process(self.caller, atoms);
        let mut found = Vec::new();
        let walk = {
            let _lock = self.table.mutation_read_via(self.via_name)?;
            // Protection can change between slices; a resumed scan re-checks
            // read access as OTP does when the scan traps back to `select/1`.
            if !self.table.can_read(self.caller) {
                set_ets_cause("access");
                return Err(HeapErr::BadArg);
            }
            self.table.table.ordered_select_walk(
                heap,
                &self.ms,
                &host,
                from,
                backward,
                end,
                self.chunk,
                SELECT_ROUND,
                Some(&mut found),
                &mut self.got,
            )?
        };
        roots.extend_from_slice(&found);
        let visited = u32::try_from(walk.visited).unwrap_or(u32::MAX).max(1);
        // Completion builds the whole result list in this one step; bill it.
        let built = u32::try_from(roots.len() - PAGE_ACC).unwrap_or(u32::MAX);
        let round_done = !walk.exhausted || (self.chunk > 0 && self.got == self.chunk);
        let fixed_end = roots[PAGE_END];
        let past_end = |heap: &HeapMut<'_>, key: RawWord| {
            !fixed_end.is_nil()
                && cmp_partly_bound(heap, fixed_end, heap, key, atoms)
                    == if backward {
                        core::cmp::Ordering::Greater
                    } else {
                        core::cmp::Ordering::Less
                    }
        };
        let eot = end_of_table_word(atoms);
        match walk.last {
            Some(key) if !round_done && (first || !past_end(heap, key)) => {
                roots[PAGE_LAST] = key;
                Ok((PageStep::More, visited))
            }
            _ if self.chunk == 0 => {
                let all = list_from_iter(heap, roots[PAGE_ACC..].iter().rev().copied());
                Ok((PageStep::Done(all), visited.saturating_add(built)))
            }
            last => {
                let page = list_from_slice(heap, &roots[PAGE_ACC..]);
                let visited = visited.saturating_add(built);
                let Some(last) = last.filter(|_| round_done && self.got >= self.chunk) else {
                    let result = if self.got == 0 {
                        eot
                    } else {
                        heap.alloc_tuple2(page, eot)
                    };
                    return Ok((PageStep::Done(result), visited));
                };
                let ms_ref = if roots[PAGE_MS_REF].is_nil() {
                    CoreEtsRegistry::alloc_select_spec(heap, &self.cold, &self.ms)
                } else {
                    roots[PAGE_MS_REF]
                };
                let cont = heap.alloc_tuple(&[
                    roots[PAGE_TID],
                    last,
                    roots[PAGE_END],
                    RawWord::small(self.chunk as i64),
                    ms_ref,
                    RawWord::nil(),
                    RawWord::small(i64::from(self.reverse)),
                    RawWord::small(0),
                ]);
                Ok((PageStep::Done(heap.alloc_tuple2(page, cont)), visited))
            }
        }
    }
}

impl CoreYieldingBif for OrderedPage {
    fn step(
        &mut self,
        ctx: &mut BifCtx<'_>,
        atoms: &AtomTable,
        _resources: &mut ColdResourceTable,
        roots: &mut ProcWordVec,
        _reductions_budget: u32,
    ) -> CoreYieldStep {
        match self.round(&mut ctx.heap, atoms, roots, None) {
            Ok((PageStep::More, reductions)) => CoreYieldStep::BudgetExhausted { reductions },
            Ok((PageStep::Done(result), reductions)) => {
                CoreYieldStep::Complete { result, reductions }
            }
            Err(e) => CoreYieldStep::Failed {
                err: BifErr::from_heap_err(e),
                culprit: RawWord::nil(),
                reductions: 1,
            },
        }
    }
}

/// The payload of a compiled match specification's magic reference
/// (`ets:match_spec_compile/1` and a select continuation's `MatchSpec`): a
/// VM cold handle, so it lives exactly as long as some term names it.
struct CompiledSpecs {
    table: Arc<CompiledMatchSpec>,
    /// The `match_spec_run_r/3` form, compiled only by `match_spec_compile/1`.
    run: Option<Arc<CompiledMatchSpec>>,
}

/// The compiled specification the handle `w` names, while it is live.
fn compiled_specs<R>(
    heap: &HeapMut<'_>,
    cold: &SharedColdResourceTable,
    w: RawWord,
    f: impl FnOnce(&CompiledSpecs) -> R,
) -> Option<R> {
    let id = read_cold_handle_in_heap(heap, w)?;
    cold.with_resource::<CompiledSpecs, R>(id.slot_idx, id.generation, f)
}

/// A new magic reference to `specs` in `heap`.
fn alloc_compiled_specs(
    heap: &mut HeapMut<'_>,
    cold: &SharedColdResourceTable,
    specs: CompiledSpecs,
) -> RawWord {
    alloc_cold_handle_in_heap(heap, &cold.alloc_resource(specs))
}

struct CoreEtsRegistryInner {
    tables: HashMap<u64, Arc<CoreEtsTable>>,
    named: HashMap<u32, u64>,
    order: Vec<u64>,
    next_id: u64,
    next_req_id: u64,
    max_tables: u32,
}

impl CoreEtsRegistryInner {
    /// Whether a call that addressed table `id` through `via_name` still reaches
    /// it: always for a call by table id (`None`), and for a call by name only
    /// while the directory still maps that name to the table.
    fn names_table(&self, via_name: Option<u32>, id: u64) -> bool {
        via_name.is_none_or(|name| self.named.get(&name) == Some(&id))
    }
}

/// Host process-table callbacks bound onto [`CoreEtsRegistry`] by a multi-scheduler VM.
#[derive(Clone, Default)]
pub struct CoreEtsHostHooks {
    /// Process-liveness oracle (`dir.is_alive(pid)`).
    pub is_alive: Option<Arc<dyn Fn(RawWord) -> bool + Send + Sync>>,
    /// Mailbox delivery sink for `'ETS-TRANSFER'` messages (`give_away/3` & heir transfer).
    pub on_transfer: Option<Arc<dyn Fn(CoreEtsOwnerTransfer) + Send + Sync>>,
    /// Self-mailbox delivery sink for `ets:internal_request_all/0`.
    pub on_self_message: Option<Arc<dyn Fn(RawWord, DetachedRow) + Send + Sync>>,
    /// Configured scheduler count (`0` defaults to `1`).
    pub scheduler_count: usize,
}

/// VM-wide ETS registry owning named/anonymous table indices,
/// access modes, owner/heir transfer lifecycle, compiled match specs, and pagination continuations.
pub struct CoreEtsRegistry {
    inner: RwLock<CoreEtsRegistryInner>,
    atoms: Arc<AtomTable>,
    host_hooks: RwLock<CoreEtsHostHooks>,
    super_users: Arc<EtsSuperUsers>,
    /// Serializes atom-table admission and remembers how much of one external
    /// table has already been checked against this registry's own.
    atom_sync: Mutex<AtomSyncState>,
}

/// The prefix of one external [`AtomTable`] already verified identical to the
/// registry's own. Atom tables are append-only, so a verified prefix stays so.
#[derive(Default)]
struct AtomSyncState {
    external_id: u64,
    verified_len: usize,
}

/// An external [`AtomTable`] that does not extend the registry's own: raw atom
/// ids from it would name different atoms inside the registry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AtomTableMismatch {
    /// The first atom id the two tables disagree on.
    pub first_mismatch: usize,
}

impl core::fmt::Display for AtomTableMismatch {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(
            f,
            "atom table does not extend the ETS registry's (first mismatch at atom id {})",
            self.first_mismatch
        )
    }
}

impl std::error::Error for AtomTableMismatch {}

impl From<AtomTableMismatch> for HeapErr {
    fn from(_: AtomTableMismatch) -> Self {
        Self::BadArg
    }
}

impl Default for CoreEtsRegistry {
    fn default() -> Self {
        Self::new()
    }
}

/// Snapshot of an ETS table's active `ets:safe_fixtable/2` fixation state.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct EtsFixationSnapshot {
    /// Per-process `(pid, count)` fixation counts (`count >= 1`).
    pub processes: Vec<(RawWord, usize)>,
    /// Unix timestamp in microseconds when the first active fixation started.
    pub first_fix_unix_micros: Option<u64>,
    /// Monotonic timestamp in nanoseconds when the first active fixation started.
    pub first_fix_monotonic_nanos: Option<i64>,
}

/// Portable boot-time snapshot of one ETS table inside [`CoreEtsRegistry`].
#[derive(Clone)]
pub struct EtsTableSnapshot {
    /// Internal table ID (`1..`).
    pub id_num: u64,
    /// Table reference ID (`ETS_TID_REF_FLAG | id_num`).
    pub tid_ref_id: u64,
    /// Logical ETS table type.
    pub table_type: TableType,
    /// Whether registered by `name_atom`.
    pub named_table: bool,
    /// Name atom index (`0..N_frozen`).
    pub name_atom: u32,
    /// Owner process PID word.
    pub owner_pid: RawWord,
    /// Current access policy (may change via `ets:setopts/2`).
    pub access: AccessMode,
    /// Creation-time backend privacy (`ets:new/2` with `private` access), frozen across `ets:setopts/2`.
    pub initial_private: bool,
    /// One-based tuple key position.
    pub keypos_1based: usize,
    /// `read_concurrency` flag.
    pub read_concurrency: bool,
    /// `write_concurrency` policy.
    pub write_concurrency: WriteConcurrency,
    /// `compressed` flag.
    pub compressed: bool,
    /// `decentralized_counters` flag.
    pub decentralized_counters: bool,
    /// Optional heir `(heir_pid, optional_heir_data)`.
    pub heir: Option<(RawWord, Option<DetachedRow>)>,
    /// Active `ets:safe_fixtable/2` fixation state at snapshot freeze.
    pub fixation: EtsFixationSnapshot,
    /// Detached rows stored in this table at snapshot freeze: the live tuple rows,
    /// then, for a fixed hash table, one `[Key]` list per key deleted under
    /// fixation. Those keys are what `ets:next/2` and `ets:prev/2` continue from
    /// after a delete; a list is never a live row, so restore tells the two apart.
    pub rows: Vec<DetachedRow>,
}

impl CoreEtsRegistry {
    /// Creates an empty ETS registry with an internal bootstrap [`AtomTable`].
    #[must_use]
    pub fn new() -> Self {
        Self::with_atoms(Arc::new(AtomTable::with_bootstrap()))
    }

    /// Creates an empty ETS registry sharing the VM's canonical [`AtomTable`].
    #[must_use]
    pub fn with_atoms(atoms: Arc<AtomTable>) -> Self {
        Self {
            inner: RwLock::new(CoreEtsRegistryInner {
                tables: HashMap::new(),
                named: HashMap::new(),
                order: Vec::new(),
                next_id: 1,
                next_req_id: 1,
                max_tables: u32::MAX,
            }),
            atoms,
            host_hooks: RwLock::new(CoreEtsHostHooks::default()),
            super_users: Arc::default(),
            atom_sync: Mutex::new(AtomSyncState::default()),
        }
    }

    /// Replaces every host hook: process liveness, `'ETS-TRANSFER'` delivery,
    /// the self-message sink, and the scheduler count.
    pub fn set_host_hooks(&self, hooks: CoreEtsHostHooks) {
        *self
            .host_hooks
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = hooks;
    }

    /// `erts_internal:ets_super_user/1`: makes `pid` an ETS super user, which
    /// reads and writes every table, or an ordinary process again.
    pub fn set_super_user(&self, pid: RawWord, on: bool) {
        self.super_users.set(pid, on);
    }

    /// Settles all tables owned or fixed by `exiting_pid` and delivers `'ETS-TRANSFER'`
    /// messages to live heirs via the configured [`CoreEtsHostHooks`].
    ///
    /// An heir that is the exiting owner itself never inherits. Without an
    /// `is_alive` hook every other heir counts as live. A live heir set with
    /// `{heir, Pid}` and no data takes ownership silently: no transfer event is
    /// produced for it.
    pub fn notify_owner_exit(&self, exiting_pid: RawWord) -> CoreEtsOwnerExitBatch {
        let hooks = self
            .host_hooks
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        let batch = self.handle_owner_exit(exiting_pid, |pid| {
            hooks.is_alive.as_ref().is_none_or(|f| f(pid))
        });
        if let Some(sink) = &hooks.on_transfer {
            for tr in &batch.transfers {
                sink(tr.clone());
            }
        }
        batch
    }

    /// Admits an external `AtomTable` whose raw atom ids reach this registry,
    /// copying any atoms interned there since the last call.
    ///
    /// Raw atom ids index the registry's own table, so an external table is only
    /// usable when it is the registry's table or a later state of it. A
    /// different table is checked name by name against the whole shared prefix
    /// (only the part not yet verified is re-read) and its newer atoms are
    /// appended, all under one lock so concurrent admissions cannot interleave.
    ///
    /// # Errors
    /// [`AtomTableMismatch`] when the external table disagrees with the
    /// registry's on any atom id, or has fewer atoms than the registry.
    #[inline]
    pub fn sync_atoms(&self, external: &AtomTable) -> Result<(), AtomTableMismatch> {
        if core::ptr::eq(Arc::as_ptr(&self.atoms), external) {
            return Ok(());
        }
        self.sync_atoms_slow(external)
    }

    #[cold]
    #[inline(never)]
    fn sync_atoms_slow(&self, external: &AtomTable) -> Result<(), AtomTableMismatch> {
        let mut state = self
            .atom_sync
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let external_id = external.table_id();
        let verified = if state.external_id == external_id {
            state.verified_len
        } else {
            0
        };
        // One read, so a concurrent intern cannot make the length and the tail disagree.
        let (local_len, local_tail): (usize, Vec<String>) = self
            .atoms
            .with_read_slice(|s| (s.len(), s.get(verified..).unwrap_or_default().to_vec()));
        let missing = external.with_read_slice(|ext| {
            let shared = ext
                .get(verified..local_len.min(ext.len()))
                .unwrap_or_default();
            if let Some(i) = shared.iter().zip(&local_tail).position(|(a, b)| a != b) {
                return Err(AtomTableMismatch {
                    first_mismatch: verified + i,
                });
            }
            if ext.len() < local_len {
                return Err(AtomTableMismatch {
                    first_mismatch: ext.len(),
                });
            }
            Ok(ext[local_len..].to_vec())
        })?;
        for (i, name) in missing.iter().enumerate() {
            // A fresh name takes the next id; any other id means the tables
            // diverged (the registry's table gained a name concurrently).
            let id = self.atoms.intern(name) as usize;
            if id != local_len + i {
                return Err(AtomTableMismatch { first_mismatch: id });
            }
        }
        state.external_id = external_id;
        state.verified_len = local_len + missing.len();
        Ok(())
    }

    /// Returns the total live bytes currently tracked by `OriginAlloc<Ets>`.
    #[inline]
    #[must_use]
    pub fn ets_live_bytes() -> usize {
        Ets::live_bytes()
    }

    /// Returns the total live 64-bit words currently tracked by `OriginAlloc<Ets>`.
    #[inline]
    #[must_use]
    pub fn ets_live_words() -> u64 {
        (Ets::live_bytes() / core::mem::size_of::<RawWord>()) as u64
    }

    /// Configures an explicit registry table-count ceiling (`u32::MAX` leaves table
    /// count bounded only by available memory and per-isolate quotas, matching OTP 29).
    pub fn set_max_tables(&self, limit: u32) {
        self.inner
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .max_tables = limit;
    }

    /// Returns the effective registry table-count ceiling (`u32::MAX` by default).
    #[must_use]
    pub fn max_tables(&self) -> u32 {
        self.inner
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .max_tables
    }

    /// Returns the number of live tables currently registered.
    #[must_use]
    pub fn table_count(&self) -> usize {
        self.inner
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .tables
            .len()
    }

    /// Creates and publishes a new 4-mode ETS table, returning `(table, handle_word)`.
    ///
    /// `owner_pid` is stored verbatim as the table's owning process; this
    /// boundary does not verify that it names a live process (the host reports
    /// owner exit through [`CoreEtsRegistry::handle_owner_exit`]). Heir
    /// liveness is checked when `is_process_alive` is supplied.
    ///
    /// # Errors
    /// Returns `HeapErr::BadArg` on invalid options (`keypos == 0`, `ordered_set` with
    /// `ExplicitLocks`) or duplicate `named_table` name, and `HeapErr::SystemLimit` when
    /// `max_tables` is reached.
    #[allow(clippy::too_many_arguments)]
    pub fn create_table(
        &self,
        heap: &mut HeapMut<'_>,
        atoms: &AtomTable,
        owner_pid: RawWord,
        name_atom: u32,
        opts: CoreEtsCreateOptions,
        is_process_alive: Option<&dyn Fn(RawWord) -> bool>,
    ) -> Result<(Arc<CoreEtsTable>, RawWord), HeapErr> {
        if opts.keypos_1based == 0
            || (opts.table_type == TableType::OrderedSet
                && matches!(opts.write_concurrency, WriteConcurrency::ExplicitLocks(_)))
        {
            return Err(HeapErr::BadArg);
        }
        self.sync_atoms(atoms)?;

        let resolved_heir: Option<(RawWord, Option<DetachedRow>)> =
            if let Some((heir_pid, data)) = opts.heir {
                if is_process_alive.is_some_and(|alive| !alive(heir_pid)) {
                    None
                } else {
                    Some((heir_pid, Some(data)))
                }
            } else if let Some(heir_pid) = opts.silent_heir {
                if is_process_alive.is_some_and(|alive| !alive(heir_pid)) {
                    None
                } else {
                    Some((heir_pid, None))
                }
            } else {
                None
            };

        let effective_wc =
            effective_write_concurrency(opts.table_type, opts.access, opts.write_concurrency);
        let effective_rc = opts.read_concurrency && opts.access != AccessMode::Private;
        let effective_dc = effective_wc != WriteConcurrency::Off && opts.decentralized_counters;

        let heap_wc = match effective_wc {
            WriteConcurrency::Off => EtsWriteConcurrency::Off,
            WriteConcurrency::On => EtsWriteConcurrency::On,
            WriteConcurrency::Auto => EtsWriteConcurrency::Auto,
            WriteConcurrency::ExplicitLocks(n) => EtsWriteConcurrency::ExplicitLocks(n),
        };
        let heap_opts = EtsTableOptions {
            private: opts.access == AccessMode::Private,
            read_concurrency: effective_rc,
            write_concurrency: heap_wc,
            decentralized_counters: effective_dc,
            debug_random_split_join: false,
        };

        // Pre-check directory limits and name collision before charging isolate quotas or
        // allocating storage, so rejected calls never run quota audit hooks under the write lock.
        {
            let guard = self
                .inner
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if guard.tables.len() >= guard.max_tables as usize || guard.next_id > ETS_REF_ID_MASK {
                return Err(HeapErr::SystemLimit);
            }
            if opts.named_table && guard.named.contains_key(&name_atom) {
                set_ets_cause("already_exists");
                return Err(HeapErr::BadArg);
            }
        }

        let _byte_quota_res = if dreamvm_core_heap::quota::has_active_isolate_quota() {
            let est = estimate_new_table_bytes(
                opts.table_type,
                opts.access,
                effective_rc,
                effective_wc,
                effective_dc,
            );
            let res = dreamvm_core_heap::quota::with_current_isolate_quota(|acct| {
                acct.try_reserve_ets_bytes(est)
            });
            if let Some(None) = res {
                return Err(HeapErr::SystemLimit);
            }
            res.flatten()
        } else {
            None
        };
        // Acquire the isolate table-count reservation outside `self.inner.write()` so any
        // synchronous quota audit hook never executes under the ETS directory guard.
        // On a subsequent race failure below, `Drop` releases the reservation automatically.
        let quota_reservation = EtsTableQuotaReservation::try_acquire()?;
        let inner_table = Arc::new(EtsTable::with_options(
            to_heap_table_type(opts.table_type),
            opts.keypos_1based,
            Some(Arc::clone(&self.atoms)),
            heap_opts,
        )?);
        let base_ets_words = base_words(&inner_table);
        let atoms_ptr = Arc::as_ptr(&self.atoms) as usize;

        let mut guard = self
            .inner
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if guard.tables.len() >= guard.max_tables as usize {
            return Err(HeapErr::SystemLimit);
        }
        if opts.named_table && guard.named.contains_key(&name_atom) {
            set_ets_cause("already_exists");
            return Err(HeapErr::BadArg);
        }

        let id_num = guard.next_id;
        if id_num > ETS_REF_ID_MASK {
            return Err(HeapErr::SystemLimit);
        }
        guard.next_id = id_num.checked_add(1).ok_or(HeapErr::SystemLimit)?;
        let tid_ref_id = ETS_TID_REF_FLAG | id_num;

        let table = Arc::new(CoreEtsTable {
            id: TableId(id_num),
            tid_ref_id,
            table_type: opts.table_type,
            named_table: opts.named_table,
            keypos_1based: opts.keypos_1based,
            initial_private: opts.access == AccessMode::Private,
            read_concurrency: effective_rc,
            write_concurrency: effective_wc,
            compressed: opts.compressed,
            decentralized_counters: effective_dc,
            atoms_ptr,
            base_ets_words,
            alive_in_registry: AtomicBool::new(true),
            registered_name_atom: AtomicU32::new(if opts.named_table {
                name_atom
            } else {
                u32::MAX
            }),
            rename_seq: AtomicU64::new(0),
            owner_pid_raw: AtomicU64::new(owner_pid.0),
            access_raw: AtomicU8::new(access_to_u8(opts.access)),
            metadata: RwLock::new(CoreEtsTableMetadata {
                name_atom,
                owner_pid,
                access: opts.access,
                heir: resolved_heir,
            }),
            fixation: Mutex::new(CoreEtsFixationState::default()),
            mutation_lock: RwLock::new(()),
            literal_ms_cache: RwLock::new(LiteralMsCache::default()),
            table: inner_table,
            super_users: Arc::clone(&self.super_users),
            quota_reservation,
        });

        guard.tables.insert(id_num, Arc::clone(&table));
        guard.order.push(id_num);
        if opts.named_table {
            guard.named.insert(name_atom, id_num);
        }
        drop(guard);

        let handle = if opts.named_table {
            RawWord::atom(name_atom)
        } else {
            heap.alloc_local_ref(tid_ref_id)
        };
        Ok((table, handle))
    }

    /// Resolves a table handle (`Atom` for `named_table`, or `HDR_LOCAL_REF` tid).
    #[inline]
    #[must_use]
    pub fn resolve_table(&self, heap: &HeapMut<'_>, tab: RawWord) -> Option<Arc<CoreEtsTable>> {
        let guard = self
            .inner
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let id = if let Some(atom_id) = tab.as_atom() {
            *guard.named.get(&atom_id)?
        } else {
            let ref_id = read_local_ref_id(heap, tab)?;
            if (ref_id & ETS_REF_KIND_MASK) != ETS_TID_REF_FLAG {
                return None;
            }
            ref_id & ETS_REF_ID_MASK
        };
        guard.tables.get(&id).cloned()
    }

    /// Resolves a table by its internal [`TableId`].
    #[inline]
    #[must_use]
    pub fn resolve_by_id(&self, id: TableId) -> Option<Arc<CoreEtsTable>> {
        self.inner
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .tables
            .get(&id.0)
            .cloned()
    }

    /// Resolves a named table's `tid_ref_id` for `ets:whereis/1`.
    #[inline]
    #[must_use]
    pub fn whereis_ref_id(&self, name_atom: u32) -> Option<u64> {
        let guard = self
            .inner
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let &id = guard.named.get(&name_atom)?;
        guard.tables.get(&id).map(|t| t.tid_ref_id)
    }

    /// Mints a unique `HDR_LOCAL_REF` payload ID for `ets:internal_request_all/0`.
    ///
    /// # Errors
    /// Returns `HeapErr::SystemLimit` once the reference payload space is
    /// exhausted; an ID is never reused, so no later request can be confused with
    /// an earlier one.
    pub fn mint_request_ref_id(&self) -> Result<u64, HeapErr> {
        let mut guard = self
            .inner
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let rid = guard.next_req_id;
        if rid > ETS_REF_ID_MASK {
            return Err(HeapErr::SystemLimit);
        }
        guard.next_req_id = rid + 1;
        Ok(ETS_REQ_REF_FLAG | rid)
    }

    /// The live tables in creation order, for readers outside a process.
    #[must_use]
    pub fn tables(&self) -> Vec<Arc<CoreEtsTable>> {
        let guard = self
            .inner
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard
            .order
            .iter()
            .filter_map(|id| guard.tables.get(id).cloned())
            .collect()
    }

    /// Materializes `ets:all/0` as a list of live public handles in creation order.
    pub fn all_handles_in_heap(&self, heap: &mut HeapMut<'_>) -> RawWord {
        let handles: Vec<(bool, u32, u64)> = {
            let guard = self
                .inner
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard
                .order
                .iter()
                .filter_map(|id| guard.tables.get(id))
                .map(|t| (t.named_table, t.name_atom(), t.tid_ref_id))
                .collect()
        };
        let mut acc = RawWord::nil();
        for (named, name_atom, tid_ref_id) in handles.into_iter().rev() {
            let h = if named {
                RawWord::atom(name_atom)
            } else {
                heap.alloc_local_ref(tid_ref_id)
            };
            acc = heap.alloc_cons(h, acc);
        }
        acc
    }

    /// Deletes a live table (`ets:delete/1`), enforcing write access (`Public` or owner).
    ///
    /// # Errors
    /// Returns `HeapErr::BadArg` if the table does not exist or `caller` lacks write access.
    pub fn delete_table(
        &self,
        heap: &HeapMut<'_>,
        caller: RawWord,
        tab: RawWord,
    ) -> Result<(), HeapErr> {
        let Some(id) = self.resolve_table_id(heap, tab) else {
            set_ets_cause(if is_ets_tab_handle(heap, tab) {
                "id"
            } else {
                "type"
            });
            return Err(HeapErr::BadArg);
        };
        let removed = {
            let mut guard = self
                .inner
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            // The name resolved above can have been renamed away or reused by
            // now; the directory is the authority while it is held.
            if !guard.names_table(tab.as_atom(), id) {
                set_ets_cause("id");
                return Err(HeapErr::BadArg);
            }
            let Some(table) = guard.tables.get(&id) else {
                set_ets_cause("id");
                return Err(HeapErr::BadArg);
            };
            if !table.can_write(caller) {
                set_ets_cause("access");
                return Err(HeapErr::BadArg);
            }
            let Some(removed) = guard.tables.remove(&id) else {
                set_ets_cause("id");
                return Err(HeapErr::BadArg);
            };
            remove_table_indexes_locked(&mut guard, &removed);
            removed
        };
        drop(removed);
        Ok(())
    }

    /// Renames a live table (`ets:rename/2`), enforcing write access and name uniqueness.
    ///
    /// Lock order is table, then directory, then metadata. Waiting for the table
    /// lock first, with neither of the others held, lets an operation that holds
    /// it run row destructors that read the directory or the table's metadata
    /// (`name_atom`) without ever waiting on this rename. The caller's name is
    /// validated again under the directory guard, so a table renamed or deleted
    /// while this call waited fails with `badarg`.
    ///
    /// # Errors
    /// Returns `HeapErr::BadArg` on missing table, denied write access, or name collision.
    pub fn rename_table(
        &self,
        heap: &mut HeapMut<'_>,
        caller: RawWord,
        tab: RawWord,
        new_name_atom: u32,
    ) -> Result<RawWord, HeapErr> {
        let Some(table) = resolve_table_with_cause(self, heap, tab) else {
            return Err(HeapErr::BadArg);
        };
        let id = table.id.0;
        let via_name = tab.as_atom();
        // Operations admitted under the old name finish before the new one is
        // published; later ones see it and refuse the retired name.
        let _in_flight = table.mutation_write();
        let mut guard = self
            .inner
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !guard.names_table(via_name, id)
            || !guard
                .tables
                .get(&id)
                .is_some_and(|current| Arc::ptr_eq(current, &table))
        {
            set_ets_cause("id");
            return Err(HeapErr::BadArg);
        }
        let mut meta = table
            .metadata
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if meta.access != AccessMode::Public
            && meta.owner_pid != caller
            && !table.super_users.contains(caller)
        {
            set_ets_cause("access");
            return Err(HeapErr::BadArg);
        }
        let old_name = meta.name_atom;
        if table.named_table {
            if guard.named.contains_key(&new_name_atom) {
                return Err(HeapErr::BadArg);
            }
            guard.named.remove(&old_name);
            guard.named.insert(new_name_atom, id);
            table
                .registered_name_atom
                .store(new_name_atom, AtomicOrdering::Release);
            table.rename_seq.fetch_add(1, AtomicOrdering::Release);
        }
        meta.name_atom = new_name_atom;
        drop(meta);
        drop(guard);

        if table.named_table {
            Ok(RawWord::atom(new_name_atom))
        } else {
            Ok(tab)
        }
    }

    /// Transfers table ownership (`ets:give_away/3`), validating table access, recipient
    /// liveness, and ownership in OTP `erl_db.c` order outside internal locks.
    ///
    /// # Errors
    /// Returns `HeapErr::BadArg` if the table is missing, `caller` lacks write access or is
    /// not the owner, `recipient` is not a valid local pid, `recipient == caller`, or
    /// `recipient` is not alive.
    pub fn give_away_in_heap(
        &self,
        heap: &mut HeapMut<'_>,
        caller: RawWord,
        tab: RawWord,
        recipient: RawWord,
        gift_word: RawWord,
        is_process_alive: Option<&dyn Fn(RawWord) -> bool>,
    ) -> Result<CoreEtsOwnerTransfer, HeapErr> {
        let Some(table) = resolve_table_with_cause(self, heap, tab) else {
            return Err(HeapErr::BadArg);
        };
        let id = table.id.0;
        if !table.can_write(caller) {
            set_ets_cause("access");
            return Err(HeapErr::BadArg);
        }
        if recipient.as_pid().is_none() || is_process_alive.is_some_and(|alive| !alive(recipient)) {
            return Err(HeapErr::BadArg);
        }
        if table.owner_pid() != caller {
            set_ets_cause("not_owner");
            return Err(HeapErr::BadArg);
        }
        if recipient == caller {
            set_ets_cause("owner");
            return Err(HeapErr::BadArg);
        }
        let gift = DetachedRow::from_heap_mut(heap, gift_word)?;

        // Re-check recipient liveness BEFORE acquiring registry/metadata locks so external
        // callbacks never execute under internal ETS locks.
        if is_process_alive.is_some_and(|alive| !alive(recipient)) {
            return Err(HeapErr::BadArg);
        }

        let guard = self
            .inner
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(current) = guard.tables.get(&id) else {
            set_ets_cause("id");
            return Err(HeapErr::BadArg);
        };
        if !Arc::ptr_eq(current, &table) || !guard.names_table(tab.as_atom(), id) {
            set_ets_cause("id");
            return Err(HeapErr::BadArg);
        }
        let mut meta = table
            .metadata
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if meta.owner_pid != caller {
            set_ets_cause("not_owner");
            return Err(HeapErr::BadArg);
        }
        meta.owner_pid = recipient;
        table
            .owner_pid_raw
            .store(recipient.0, AtomicOrdering::Release);
        let name_atom = meta.name_atom;
        drop(meta);
        drop(guard);

        // If `recipient` exited concurrently and `handle_owner_exit(recipient)` already ran
        // before our ownership store (or has not yet settled it), revert ownership to `caller`
        // rather than leaving the table orphaned under a dead owner.
        if is_process_alive.is_some_and(|alive| !alive(recipient)) {
            let guard = self
                .inner
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(current) = guard.tables.get(&id)
                && Arc::ptr_eq(current, &table)
            {
                let mut meta = table
                    .metadata
                    .write()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if meta.owner_pid == recipient {
                    meta.owner_pid = caller;
                    table.owner_pid_raw.store(caller.0, AtomicOrdering::Release);
                    return Err(HeapErr::BadArg);
                }
            }
        }

        Ok(CoreEtsOwnerTransfer {
            recipient,
            named_table: table.named_table,
            name_atom,
            tid_ref_id: table.tid_ref_id,
            previous_owner: caller,
            data: gift,
        })
    }

    /// Updates protection and/or heir options (`ets:setopts/2`), owner-only.
    ///
    /// A protection change does not recompute the creation-time concurrency
    /// settings; `read_concurrency` / `write_concurrency` stay frozen as
    /// selected by [`effective_write_concurrency`] at creation.
    ///
    /// # Errors
    /// Returns `HeapErr::BadArg` if table is missing, `caller != owner`, or options are invalid.
    pub fn setopts_in_heap(
        &self,
        heap: &mut HeapMut<'_>,
        atoms: &AtomTable,
        caller: RawWord,
        tab: RawWord,
        opts_word: RawWord,
        is_process_alive: Option<&dyn Fn(RawWord) -> bool>,
    ) -> Result<(), HeapErr> {
        let Some(table) = resolve_table_with_cause(self, heap, tab) else {
            return Err(HeapErr::BadArg);
        };
        if !table.can_write(caller) {
            set_ets_cause("access");
            return Err(HeapErr::BadArg);
        }
        if table.owner_pid() != caller {
            return Err(HeapErr::BadArg);
        }

        let opt_list = if heap.object_tail(opts_word, TAG_TUPLE).is_some() {
            vec![opts_word]
        } else if opts_word.is_nil() || heap.object_tail(opts_word, TAG_CONS).is_some() {
            collect_proper_list(heap, opts_word)?
        } else {
            return Err(HeapErr::BadArg);
        };

        let mut new_access: Option<AccessMode> = None;
        let mut new_heir: Option<Option<(RawWord, Option<DetachedRow>)>> = None;

        for opt in opt_list {
            let tail = heap.object_tail(opt, TAG_TUPLE).ok_or(HeapErr::BadArg)?;
            let hdr = tail.first().ok_or(HeapErr::BadArg)?.0;
            if (hdr & HDR_SUBTAG_MASK) != HDR_TUPLE {
                return Err(HeapErr::BadArg);
            }
            let arity = RawWord::header_payload(hdr);
            let key_atom = tail
                .get(1)
                .and_then(|w| w.as_atom())
                .ok_or(HeapErr::BadArg)?;
            let key_name = atoms.resolve(key_atom).ok_or(HeapErr::BadArg)?;
            match (key_name.as_str(), arity) {
                ("protection", 2) => {
                    if new_access.is_some() {
                        return Err(HeapErr::BadArg);
                    }
                    let val_atom = tail
                        .get(2)
                        .and_then(|w| w.as_atom())
                        .ok_or(HeapErr::BadArg)?;
                    let val_name = atoms.resolve(val_atom).ok_or(HeapErr::BadArg)?;
                    new_access = Some(match val_name.as_str() {
                        "public" => AccessMode::Public,
                        "protected" => AccessMode::Protected,
                        "private" => AccessMode::Private,
                        _ => return Err(HeapErr::BadArg),
                    });
                }
                ("heir", 2) => {
                    if new_heir.is_some() {
                        return Err(HeapErr::BadArg);
                    }
                    let val = *tail.get(2).ok_or(HeapErr::BadArg)?;
                    if let Some(val_atom) = val.as_atom() {
                        if atoms.resolve(val_atom).as_deref() != Some("none") {
                            return Err(HeapErr::BadArg);
                        }
                        new_heir = Some(None);
                    } else if val.as_pid().is_some() {
                        if is_process_alive.is_some_and(|alive| !alive(val)) {
                            new_heir = Some(None);
                        } else {
                            new_heir = Some(Some((val, None)));
                        }
                    } else {
                        return Err(HeapErr::BadArg);
                    }
                }
                ("heir", 3) => {
                    if new_heir.is_some() {
                        return Err(HeapErr::BadArg);
                    }
                    let heir_pid = *tail.get(2).ok_or(HeapErr::BadArg)?;
                    if heir_pid.as_pid().is_none() {
                        return Err(HeapErr::BadArg);
                    }
                    let heir_data = *tail.get(3).ok_or(HeapErr::BadArg)?;
                    if is_process_alive.is_some_and(|alive| !alive(heir_pid)) {
                        new_heir = Some(None);
                    } else {
                        let detached = DetachedRow::from_heap_mut(heap, heir_data)?;
                        new_heir = Some(Some((heir_pid, Some(detached))));
                    }
                }
                _ => return Err(HeapErr::BadArg),
            }
        }

        let directory = self
            .inner
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !directory.names_table(tab.as_atom(), table.id.0) {
            set_ets_cause("id");
            return Err(HeapErr::BadArg);
        }
        let mut meta = table
            .metadata
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if meta.owner_pid != caller {
            if meta.access != AccessMode::Public && !table.super_users.contains(caller) {
                set_ets_cause("access");
            }
            return Err(HeapErr::BadArg);
        }
        if let Some(acc) = new_access {
            meta.access = acc;
            table
                .access_raw
                .store(access_to_u8(acc), AtomicOrdering::Release);
        }
        // A replaced heir's detached row can carry a resource's last custody, and
        // an immediate-drop destructor may re-enter this metadata lock, so the
        // replaced value drops only after the write guard releases.
        let retired_heir = new_heir.map(|h| core::mem::replace(&mut meta.heir, h));
        drop(meta);
        drop(directory);
        drop(retired_heir);
        Ok(())
    }

    /// Settles all tables owned by (or fixed by) an exiting process without invoking
    /// external liveness callbacks or dropping table slabs under internal registry locks.
    pub fn handle_owner_exit(
        &self,
        exiting_pid: RawWord,
        mut heir_is_live: impl FnMut(RawWord) -> bool,
    ) -> CoreEtsOwnerExitBatch {
        let all_tables: Vec<Arc<CoreEtsTable>> = {
            let guard = self
                .inner
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.tables.values().cloned().collect()
        };
        for t in &all_tables {
            t.release_fixations_for_pid(exiting_pid);
        }
        self.super_users.set(exiting_pid, false);

        let mut liveness_cache: HashMap<u64, bool> = HashMap::new();
        let mut transfers = Vec::new();
        let mut destroyed_tables = Vec::new();
        let mut retired_slabs: Vec<Arc<CoreEtsTable>> = Vec::new();

        // Pre-probe currently visible heirs outside the write lock on the first pass.
        {
            let initial_heirs: Vec<RawWord> = {
                let guard = self
                    .inner
                    .read()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                guard
                    .order
                    .iter()
                    .filter_map(|id| guard.tables.get(id))
                    .filter_map(|t| {
                        let meta = t
                            .metadata
                            .read()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        if meta.owner_pid != exiting_pid {
                            return None;
                        }
                        meta.heir
                            .as_ref()
                            .map(|(hp, _)| *hp)
                            .filter(|hp| *hp != exiting_pid)
                    })
                    .collect()
            };
            for hp in initial_heirs {
                liveness_cache
                    .entry(hp.0)
                    .or_insert_with(|| heir_is_live(hp));
            }
        }

        loop {
            let mut unqueried_heirs: Vec<RawWord> = Vec::new();
            {
                let mut guard = self
                    .inner
                    .write()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let mut owned: Vec<(u64, Arc<CoreEtsTable>)> = guard
                    .order
                    .iter()
                    .filter_map(|id| guard.tables.get(id).map(|t| (*id, Arc::clone(t))))
                    .collect();
                owned.sort_unstable_by_key(|(id, _)| *id);

                let mut any_removed = false;
                for (id, table) in owned {
                    let mut meta = table
                        .metadata
                        .write()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    if meta.owner_pid != exiting_pid {
                        continue;
                    }
                    let live_heir = match &meta.heir {
                        Some((hp, data)) if *hp != exiting_pid => match liveness_cache.get(&hp.0) {
                            Some(&true) => Some((*hp, data.clone())),
                            Some(&false) => None,
                            None => {
                                // Never assume an unprobed current heir is dead: defer this
                                // table until `hp` is probed outside all registry locks.
                                unqueried_heirs.push(*hp);
                                continue;
                            }
                        },
                        _ => None,
                    };

                    if let Some((heir_pid, maybe_data)) = live_heir {
                        meta.owner_pid = heir_pid;
                        table
                            .owner_pid_raw
                            .store(heir_pid.0, AtomicOrdering::Release);
                        let name_atom = meta.name_atom;
                        drop(meta);
                        if let Some(data) = maybe_data {
                            transfers.push(CoreEtsOwnerTransfer {
                                recipient: heir_pid,
                                named_table: table.named_table,
                                name_atom,
                                tid_ref_id: table.tid_ref_id,
                                previous_owner: exiting_pid,
                                data,
                            });
                        }
                    } else {
                        drop(meta);
                        drop(table);
                        if let Some(removed) = guard.tables.remove(&id) {
                            retire_table_entry_locked(&mut guard, &removed);
                            any_removed = true;
                            destroyed_tables.push(TableId(id));
                            retired_slabs.push(removed);
                        }
                    }
                }
                if any_removed {
                    let inner = &mut *guard;
                    inner.order.retain(|id| inner.tables.contains_key(id));
                }
            }
            if unqueried_heirs.is_empty() {
                break;
            }
            for hp in unqueried_heirs {
                liveness_cache
                    .entry(hp.0)
                    .or_insert_with(|| heir_is_live(hp));
            }
        }
        drop(all_tables);
        drop(retired_slabs);

        CoreEtsOwnerExitBatch {
            transfers,
            destroyed_tables,
        }
    }

    /// Destroys all tables owned by `exiting_pid` without heir transfer (whole-VM shutdown),
    /// releasing table slabs after dropping the directory lock.
    pub fn shutdown_owner_without_heir(&self, exiting_pid: RawWord) -> usize {
        let mut retired: Vec<Arc<CoreEtsTable>> = Vec::new();
        {
            let mut guard = self
                .inner
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let owned_ids: Vec<u64> = guard
                .tables
                .iter()
                .filter(|(_, t)| t.owner_pid() == exiting_pid)
                .map(|(id, _)| *id)
                .collect();
            for id in owned_ids {
                if let Some(removed) = guard.tables.remove(&id) {
                    retire_table_entry_locked(&mut guard, &removed);
                    retired.push(removed);
                }
            }
            if !retired.is_empty() {
                let inner = &mut *guard;
                inner.order.retain(|id| inner.tables.contains_key(id));
            }
        }
        let count = retired.len();
        drop(retired);
        count
    }

    #[inline]
    fn resolve_table_id(&self, heap: &HeapMut<'_>, tab: RawWord) -> Option<u64> {
        if let Some(atom_id) = tab.as_atom() {
            let guard = self
                .inner
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            return guard.named.get(&atom_id).copied();
        }
        let ref_id = read_local_ref_id(heap, tab)?;
        if (ref_id & ETS_REF_KIND_MASK) != ETS_TID_REF_FLAG {
            return None;
        }
        Some(ref_id & ETS_REF_ID_MASK)
    }

    /// A reference naming `ms` for a select continuation (`MSRef`).
    fn alloc_select_spec(
        heap: &mut HeapMut<'_>,
        cold: &SharedColdResourceTable,
        ms: &Arc<CompiledMatchSpec>,
    ) -> RawWord {
        alloc_compiled_specs(
            heap,
            cold,
            CompiledSpecs {
                table: Arc::clone(ms),
                run: None,
            },
        )
    }

    /// The table form of the compiled match specification `w` names.
    fn select_spec(
        heap: &HeapMut<'_>,
        cold: &SharedColdResourceTable,
        w: RawWord,
    ) -> Option<Arc<CompiledMatchSpec>> {
        compiled_specs(heap, cold, w, |c| Arc::clone(&c.table))
    }

    /// Compiles a standalone match specification (`ets:match_spec_compile/1`) and returns
    /// its `HDR_LOCAL_REF` handle.
    ///
    /// # Errors
    /// Returns `HeapErr::BadArg` if `ms_word` is not a valid table match specification.
    pub fn compile_match_spec_in_heap(
        &self,
        heap: &mut HeapMut<'_>,
        atoms: &AtomTable,
        cold: &SharedColdResourceTable,
        ms_word: RawWord,
    ) -> Result<RawWord, HeapErr> {
        self.sync_atoms(atoms)?;
        let table_ms = Arc::new(CompiledMatchSpec::compile_from_heap(heap, atoms, ms_word)?);
        let _ = table_ms.ensure_jit_compiled();
        let wrapped_ms_word = rewrite_ms_for_tuple1_eval(heap, atoms, ms_word)?;
        let runner_ms = Arc::new(CompiledMatchSpec::compile_from_heap(
            heap,
            atoms,
            wrapped_ms_word,
        )?);
        let _ = runner_ms.ensure_jit_compiled();
        Ok(alloc_compiled_specs(
            heap,
            cold,
            CompiledSpecs {
                table: table_ms,
                run: Some(runner_ms),
            },
        ))
    }

    /// Whether `term` is a live compiled match specification (`ets:is_compiled_ms/1`).
    #[inline]
    #[must_use]
    pub fn is_compiled_ms_in_heap(
        heap: &HeapMut<'_>,
        cold: &SharedColdResourceTable,
        term: RawWord,
    ) -> bool {
        compiled_specs(heap, cold, term, |_| ()).is_some()
    }

    /// Evaluates a compiled match specification across `list_word`, prepending matched results
    /// onto `acc_word` (`ets:match_spec_run_r/3`).
    ///
    /// # Errors
    /// Returns `HeapErr::BadArg` if `cms_word` is not a valid compiled match specification or
    /// `list_word` is not a proper list.
    #[allow(clippy::too_many_arguments)]
    pub fn match_spec_run_r_in_heap(
        &self,
        heap: &mut HeapMut<'_>,
        caller: RawWord,
        atoms: &AtomTable,
        cold: &SharedColdResourceTable,
        list_word: RawWord,
        cms_word: RawWord,
        mut acc_word: RawWord,
    ) -> Result<RawWord, HeapErr> {
        let runner_ms = compiled_specs(heap, cold, cms_word, |c| c.run.clone())
            .flatten()
            .ok_or(HeapErr::BadArg)?;

        if list_word.is_nil() {
            return Ok(acc_word);
        }
        self.sync_atoms(atoms)?;
        let items = collect_proper_list(heap, list_word)?;
        let host = LocalProcess {
            self_pid: caller,
            node: resolve_local_node_atom(atoms),
        };
        let mut scan = dreamvm_core_heap::match_spec::ScanState::new();
        for item in items {
            let wrapped = heap.alloc_tuple(&[item]);
            let row = DetachedRow::from_heap_mut(heap, wrapped)?;
            if let Some(val) = runner_ms.eval_row_to_heap(&row, &mut scan, Some(atoms), &host, heap)
            {
                acc_word = heap.alloc_cons(val, acc_word);
            }
        }
        Ok(acc_word)
    }

    /// `ets:select/3`, `ets:select_reverse/3`, `ets:match/3`, and
    /// `ets:match_object/3`: the first chunk of at most `chunk` results and an
    /// OTP continuation, `{Tid, LastKey, EndCondition, ChunkSize, MSRef, [],
    /// Reverse, 0}` for an ordered table (`db_select_chunk_tree_common`) and
    /// `{Tid, Slot, ChunkSize, MSRef, Rest, RestCount}` for a hash table
    /// (`db_select_chunk_hash`). `heads` are the match specification's match
    /// heads, which bound the keys it can match.
    ///
    /// An `ordered_set` scan runs in rounds of at most 1,000 objects, each billed
    /// by the objects it evaluated. A page that needs more than one round comes
    /// back as [`SelectPage::Paused`], to be continued as a yielding BIF, so a
    /// sparse match never keeps a scheduler for a whole table.
    ///
    /// # Errors
    /// Returns `HeapErr::BadArg` on denied read access or `chunk == 0`.
    #[allow(clippy::too_many_arguments)]
    pub fn select_chunk_page(
        &self,
        heap: &mut HeapMut<'_>,
        atoms: &AtomTable,
        cold: &SharedColdResourceTable,
        caller: RawWord,
        tab: RawWord,
        ms: Arc<CompiledMatchSpec>,
        heads: &[RawWord],
        chunk: usize,
        reverse: bool,
    ) -> Result<SelectPage, HeapErr> {
        let Some(table) = resolve_table_with_cause(self, heap, tab) else {
            return Err(HeapErr::BadArg);
        };
        if !table.can_read(caller) {
            set_ets_cause("access");
            return Err(HeapErr::BadArg);
        }
        if chunk == 0 {
            return Err(HeapErr::BadArg);
        }
        self.sync_atoms(atoms)?;
        let host = table.process(caller, atoms);
        let eot = end_of_table_word(atoms);
        let keypos = table.keypos_1based;
        if table.table_type != TableType::OrderedSet {
            let mut matches = VecDeque::new();
            let mut got = 0usize;
            let slot = {
                let _lock = table.mutation_read_via(tab.as_atom())?;
                match hash_key_plan(heap, atoms, heads, keypos) {
                    HashKeyPlan::NothingCanMatch => return Ok(SelectPage::Done(eot)),
                    HashKeyPlan::Keys(keys) => {
                        table.table.hash_select_keys(
                            heap,
                            &ms,
                            &host,
                            &keys,
                            &mut matches,
                            &mut got,
                        )?;
                        None
                    }
                    HashKeyPlan::Scan => {
                        if table.table.is_empty() {
                            return Ok(SelectPage::Done(eot));
                        }
                        table.table.hash_select_walk(
                            heap,
                            &ms,
                            &host,
                            0,
                            chunk,
                            &mut matches,
                            &mut got,
                        )?
                    }
                }
            };
            // `select_chunk_on_loop_ended`: the newest surplus results are the rest.
            let rest: Vec<RawWord> = if got > chunk {
                matches.drain(..got - chunk).collect()
            } else {
                Vec::new()
            };
            return self
                .hash_chunk_result(
                    heap, cold, &table, tab, &ms, None, slot, chunk, &matches, &rest, eot,
                )
                .map(SelectPage::Done);
        }
        let (from, end) = match ordered_key_bounds(heap, atoms, heads, keypos) {
            KeyBounds::Impossible => return Ok(SelectPage::Done(eot)),
            KeyBounds::Bound(key) => {
                let mut found = Vec::new();
                let mut got = 0usize;
                {
                    let _lock = table.mutation_read_via(tab.as_atom())?;
                    table.table.ordered_select_key(
                        heap,
                        &ms,
                        &host,
                        key,
                        Some(&mut found),
                        &mut got,
                    )?;
                }
                if found.is_empty() {
                    return Ok(SelectPage::Done(eot));
                }
                let list = list_from_slice(heap, &found);
                return Ok(SelectPage::Done(heap.alloc_tuple2(list, eot)));
            }
            KeyBounds::Partly { least, most } if reverse => {
                (WalkFrom::PartlyBound(most), Some(least))
            }
            KeyBounds::Partly { least, most } => (WalkFrom::PartlyBound(least), Some(most)),
            KeyBounds::Unbound => (WalkFrom::End, None),
        };
        let roots = OrderedPage::new_roots(tab, end.unwrap_or(RawWord::nil()), RawWord::nil());
        let page = OrderedPage {
            table,
            via_name: tab.as_atom(),
            caller,
            ms,
            cold: cold.clone(),
            chunk,
            reverse,
            got: 0,
        };
        page.advance(heap, atoms, roots, Some((from, end)))
    }

    /// [`Self::select_chunk_page`] run to completion within the call, for callers
    /// that cannot give up their turn between rounds.
    ///
    /// # Errors
    /// The errors of [`Self::select_chunk_page`].
    #[allow(clippy::too_many_arguments)]
    pub fn select_chunk_in_heap(
        &self,
        heap: &mut HeapMut<'_>,
        atoms: &AtomTable,
        cold: &SharedColdResourceTable,
        caller: RawWord,
        tab: RawWord,
        ms: Arc<CompiledMatchSpec>,
        heads: &[RawWord],
        chunk: usize,
        reverse: bool,
    ) -> Result<RawWord, HeapErr> {
        self.select_chunk_page(heap, atoms, cold, caller, tab, ms, heads, chunk, reverse)?
            .finish(heap, atoms)
    }

    /// A hash select's chunk: `{Page, Continuation}` while a rest or a slot
    /// remains, `{Page, '$end_of_table'}` for a last page, and
    /// `'$end_of_table'` once nothing is left.
    #[allow(clippy::too_many_arguments)]
    fn hash_chunk_result(
        &self,
        heap: &mut HeapMut<'_>,
        cold: &SharedColdResourceTable,
        table: &CoreEtsTable,
        tid: RawWord,
        ms: &Arc<CompiledMatchSpec>,
        ms_ref: Option<RawWord>,
        slot: Option<usize>,
        chunk: usize,
        page: &VecDeque<RawWord>,
        rest: &[RawWord],
        eot: RawWord,
    ) -> Result<RawWord, HeapErr> {
        let page_w = list_from_iter(heap, page.iter().copied());
        if rest.is_empty() && slot.is_none() {
            return Ok(if page.is_empty() {
                eot
            } else {
                heap.alloc_tuple2(page_w, eot)
            });
        }
        // `select_chunk_on_loop_ended` names the table by its identifier.
        let tid = if tid.is_atom() {
            heap.alloc_local_ref(table.tid_ref_id)
        } else {
            tid
        };
        let ms_ref = match ms_ref {
            Some(r) => r,
            None => Self::alloc_select_spec(heap, cold, ms),
        };
        let rest_w = list_from_slice(heap, rest);
        let slot_w = RawWord::small(slot.map_or(-1, |s| s as i64));
        let cont = heap.alloc_tuple(&[
            tid,
            slot_w,
            RawWord::small(chunk as i64),
            ms_ref,
            rest_w,
            RawWord::small(rest.len() as i64),
        ]);
        Ok(heap.alloc_tuple2(page_w, cont))
    }

    /// `ets:select/1` and its `select_reverse/1`, `match/1`, and
    /// `match_object/1` aliases: resumes an OTP select continuation
    /// (`db_select_continue_tree_common`, `db_select_continue_hash`).
    ///
    /// An `ordered_set` continuation resumes as rounds of the same page scan as
    /// [`Self::select_chunk_page`].
    ///
    /// # Errors
    /// Returns `HeapErr::BadArg` for a malformed continuation, a missing table,
    /// or denied read access.
    pub fn select_continue_page(
        &self,
        heap: &mut HeapMut<'_>,
        atoms: &AtomTable,
        cold: &SharedColdResourceTable,
        caller: RawWord,
        cont_term: RawWord,
    ) -> Result<SelectPage, HeapErr> {
        let eot = end_of_table_word(atoms);
        if cont_term == eot {
            return Ok(SelectPage::Done(cont_term));
        }
        // The continuation fields are read straight out of the tuple tail so a
        // malformed shape is refused without first copying the whole carrier.
        // The field slice is bounded by the arity, so an adjacent heap object
        // is never mistaken for the table identifier of a short tuple.
        let tail = heap
            .object_tail(cont_term, TAG_TUPLE)
            .ok_or(HeapErr::BadArg)?;
        let arity = RawWord::header_payload(tail.first().ok_or(HeapErr::BadArg)?.0);
        let fields = tail.get(1..=arity).unwrap_or(&[]);
        let tab_word = *fields.first().ok_or(HeapErr::BadArg)?;
        let Some(table) = self.resolve_table(heap, tab_word) else {
            if is_ets_tab_handle(heap, tab_word) {
                set_ets_cause("id");
            }
            return Err(HeapErr::BadArg);
        };
        if !table.can_read(caller) {
            set_ets_cause("access");
            return Err(HeapErr::BadArg);
        }
        self.sync_atoms(atoms)?;
        let host = table.process(caller, atoms);
        let small = |w: RawWord| w.as_small().ok_or(HeapErr::BadArg);
        if table.table_type == TableType::OrderedSet {
            let Some(
                [
                    tid,
                    last_key,
                    end_w,
                    chunk_w,
                    ms_w,
                    accum_w,
                    reverse_w,
                    got_w,
                ],
            ) = <&[RawWord; 8]>::try_from(fields).ok().copied()
            else {
                return Err(HeapErr::BadArg);
            };
            let chunk = usize::try_from(small(chunk_w)?).map_err(|_| HeapErr::BadArg)?;
            let got = usize::try_from(small(got_w)?).map_err(|_| HeapErr::BadArg)?;
            let accum = collect_proper_list(heap, accum_w)?;
            // The count and the retained results describe one set of rows.
            if accum.len() != got {
                return Err(HeapErr::BadArg);
            }
            // A page that is already full has nothing left to resume: the walk
            // stops on `got == chunk`, which the first new match would step past.
            if chunk > 0 && got >= chunk {
                return Err(HeapErr::BadArg);
            }
            let ms = Self::select_spec(heap, cold, ms_w).ok_or(HeapErr::BadArg)?;
            let mut roots = OrderedPage::new_roots(tid, end_w, ms_w);
            roots[PAGE_LAST] = last_key;
            // The continuation keeps the newest result first; the page keeps them
            // in the order the scan found them.
            roots.extend(accum.iter().rev().copied());
            let page = OrderedPage {
                table,
                via_name: tab_word.as_atom(),
                caller,
                ms,
                cold: cold.clone(),
                chunk,
                reverse: small(reverse_w)? != 0,
                got,
            };
            return page.advance(heap, atoms, roots, None);
        }
        // OTP also accepts the 7-tuple its own select trap carries.
        let (tid, slot_w, chunk_w, ms_w, rest_w, got_w) = match fields {
            [a, b, c, d, e, f] => (*a, *b, *c, *d, *e, *f),
            [a, b, c, d, e, f, g] if g.as_small().is_some() => (*a, *b, *c, *d, *e, *f),
            _ => return Err(HeapErr::BadArg),
        };
        let slot = small(slot_w)?;
        let chunk = usize::try_from(small(chunk_w)?).map_err(|_| HeapErr::BadArg)?;
        let ms = Self::select_spec(heap, cold, ms_w).ok_or(HeapErr::BadArg)?;
        let mut matches: VecDeque<RawWord> = collect_proper_list(heap, rest_w)?.into();
        let mut got = usize::try_from(small(got_w)?).map_err(|_| HeapErr::BadArg)?;
        // The count and the retained results describe one set of rows.
        if matches.len() != got {
            return Err(HeapErr::BadArg);
        }
        let mut next = usize::try_from(slot).ok();
        if let Some(from) = next
            && (chunk == 0 || got < chunk)
        {
            let _lock = table.mutation_read_via(tab_word.as_atom())?;
            next = table.table.hash_select_walk(
                heap,
                &ms,
                &host,
                from,
                chunk,
                &mut matches,
                &mut got,
            )?;
        }
        if chunk == 0 {
            return Ok(SelectPage::Done(list_from_iter(
                heap,
                matches.iter().copied(),
            )));
        }
        // `select_chunk_continue_on_loop_ended`: the surplus is popped off the
        // front of the matches into the rest, reversing it.
        let mut rest = Vec::new();
        while got > chunk {
            let Some(w) = matches.pop_front() else {
                break;
            };
            rest.insert(0, w);
            got -= 1;
        }
        self.hash_chunk_result(
            heap,
            cold,
            &table,
            tid,
            &ms,
            Some(ms_w),
            next,
            chunk,
            &matches,
            &rest,
            eot,
        )
        .map(SelectPage::Done)
    }

    /// [`Self::select_continue_page`] run to completion within the call.
    ///
    /// # Errors
    /// The errors of [`Self::select_continue_page`].
    pub fn select_continue_in_heap(
        &self,
        heap: &mut HeapMut<'_>,
        atoms: &AtomTable,
        cold: &SharedColdResourceTable,
        caller: RawWord,
        cont_term: RawWord,
    ) -> Result<RawWord, HeapErr> {
        self.select_continue_page(heap, atoms, cold, caller, cont_term)?
            .finish(heap, atoms)
    }

    /// Exports `(next_id, tables_in_creation_order)` for boot snapshot capture.
    ///
    /// The directory guard is released before any table is read, so a table's
    /// lock is never waited for under it (see [`Self::rename_table`] for the lock
    /// order). Callers requiring a coherent point-in-time image across tables
    /// and shards (such as boot snapshot capture) must invoke this at a quiescent
    /// barrier.
    #[must_use]
    pub fn export_boot_snapshot(&self) -> (u64, Vec<EtsTableSnapshot>) {
        let (next_id, tables) = {
            let guard = self
                .inner
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let tables: Vec<(u64, Arc<CoreEtsTable>)> = guard
                .order
                .iter()
                .filter_map(|&id| guard.tables.get(&id).map(|t| (id, Arc::clone(t))))
                .collect();
            (guard.next_id, tables)
        };
        let mut out = Vec::with_capacity(tables.len());
        for (id_num, tbl) in &tables {
            // Rows first: the table lock is never waited for under the metadata guard.
            let rows = {
                let _lock = tbl.mutation_read();
                let mut rows = tbl.table.export_rows();
                rows.extend(tbl.table.export_fixed_anchors());
                rows
            };
            let meta = tbl
                .metadata
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let fixation = {
                let f = tbl
                    .fixation
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                EtsFixationSnapshot {
                    processes: f.processes.clone(),
                    first_fix_unix_micros: f.first_fix_unix_micros,
                    first_fix_monotonic_nanos: f.first_fix_monotonic_nanos,
                }
            };
            out.push(EtsTableSnapshot {
                id_num: *id_num,
                tid_ref_id: tbl.tid_ref_id,
                table_type: tbl.table_type,
                named_table: tbl.named_table,
                name_atom: meta.name_atom,
                owner_pid: meta.owner_pid,
                access: meta.access,
                initial_private: tbl.initial_private,
                keypos_1based: tbl.keypos_1based,
                read_concurrency: tbl.read_concurrency,
                write_concurrency: tbl.write_concurrency,
                compressed: tbl.compressed,
                decentralized_counters: tbl.decentralized_counters,
                heir: meta.heir.clone(),
                fixation,
                rows,
            });
        }
        (next_id, out)
    }

    /// Rehydrates boot ETS tables at their exact `TableId` / `tid_ref_id` handles.
    ///
    /// Validates the full snapshot inventory, destination `max_tables` ceiling, and
    /// isolate table/byte quotas before mutating the directory. Any previously
    /// published tables in this registry are invalidated and have their quota
    /// reservations released when the replacement commits.
    ///
    /// # Errors
    /// Returns [`HeapErr::BadArg`] if snapshot identities, names, options, or
    /// `next_id` are inconsistent, [`HeapErr::SystemLimit`] if destination
    /// `max_tables` or isolate quotas refuse the snapshot, or any row insertion
    /// error from `ets_full`.
    pub fn restore_boot_snapshot(
        &self,
        next_id: u64,
        mut snapshots: Vec<EtsTableSnapshot>,
    ) -> Result<(), HeapErr> {
        const MAX_SNAPSHOT_FIXATION_COUNT: usize = 65_536;

        // A decoded image may carry settings the table never stores: creation
        // forces a private table's backend to one lock with no read or write
        // concurrency, and reduces a typed lock count once. Canonicalize them
        // from the creation-time privacy (not the current protection, which
        // `ets:setopts/2` can change) so the reported settings match the
        // allocated backend. An `ordered_set` with a lock count stays as is
        // for the inventory check below to refuse.
        for snap in &mut snapshots {
            if snap.table_type == TableType::OrderedSet
                && matches!(snap.write_concurrency, WriteConcurrency::ExplicitLocks(_))
            {
                continue;
            }
            if snap.initial_private {
                snap.write_concurrency = WriteConcurrency::Off;
                snap.read_concurrency = false;
                snap.decentralized_counters = false;
            } else if let WriteConcurrency::ExplicitLocks(n) = snap.write_concurrency {
                snap.write_concurrency = WriteConcurrency::ExplicitLocks(reduce_explicit_locks(n));
            }
        }

        let effective_next_id = if snapshots.is_empty() {
            next_id.max(1)
        } else {
            next_id
        };
        if effective_next_id == 0 || effective_next_id > ETS_REF_ID_MASK.saturating_add(1) {
            return Err(HeapErr::BadArg);
        }

        let mut seen_ids = HashSet::with_capacity(snapshots.len());
        let mut seen_names = HashSet::new();
        let mut est_bytes = 0usize;
        for snap in &snapshots {
            if snap.id_num == 0
                || snap.id_num > ETS_REF_ID_MASK
                || snap.id_num >= effective_next_id
                || snap.tid_ref_id != (ETS_TID_REF_FLAG | snap.id_num)
                || snap.keypos_1based == 0
                || (snap.table_type == TableType::OrderedSet
                    && matches!(snap.write_concurrency, WriteConcurrency::ExplicitLocks(_)))
            {
                return Err(HeapErr::BadArg);
            }
            if !seen_ids.insert(snap.id_num) {
                return Err(HeapErr::BadArg);
            }
            if snap.named_table && !seen_names.insert(snap.name_atom) {
                return Err(HeapErr::BadArg);
            }
            let mut seen_fix_pids = HashSet::with_capacity(snap.fixation.processes.len());
            let mut total_fixes = 0usize;
            for &(pid, count) in &snap.fixation.processes {
                if pid.as_pid().is_none() || count == 0 || !seen_fix_pids.insert(pid.0) {
                    return Err(HeapErr::BadArg);
                }
                total_fixes = total_fixes
                    .checked_add(count)
                    .filter(|&n| n <= MAX_SNAPSHOT_FIXATION_COUNT)
                    .ok_or(HeapErr::BadArg)?;
            }
            let est_access = if snap.initial_private {
                AccessMode::Private
            } else {
                AccessMode::Public
            };
            est_bytes = est_bytes.saturating_add(estimate_new_table_bytes(
                snap.table_type,
                est_access,
                snap.read_concurrency,
                snap.write_concurrency,
                snap.decentralized_counters,
            ));
        }

        if snapshots.len() > self.max_tables() as usize {
            return Err(HeapErr::SystemLimit);
        }

        if !snapshots.is_empty() && dreamvm_core_heap::quota::has_active_isolate_quota() {
            let ok = dreamvm_core_heap::quota::with_current_isolate_quota(|acct| {
                acct.enforce_ets_bytes(est_bytes)
            })
            .unwrap_or(true);
            if !ok {
                return Err(HeapErr::SystemLimit);
            }
        }

        let mut reservations = Vec::with_capacity(snapshots.len());
        for _ in 0..snapshots.len() {
            reservations.push(EtsTableQuotaReservation::try_acquire()?);
        }

        let atoms_ptr = Arc::as_ptr(&self.atoms) as usize;
        let mut built = Vec::with_capacity(snapshots.len());
        for (snap, quota_reservation) in snapshots.into_iter().zip(reservations) {
            let heap_wc = match snap.write_concurrency {
                WriteConcurrency::Off => EtsWriteConcurrency::Off,
                WriteConcurrency::On => EtsWriteConcurrency::On,
                WriteConcurrency::Auto => EtsWriteConcurrency::Auto,
                WriteConcurrency::ExplicitLocks(n) => EtsWriteConcurrency::ExplicitLocks(n),
            };
            let heap_opts = EtsTableOptions {
                private: snap.initial_private,
                read_concurrency: snap.read_concurrency,
                write_concurrency: heap_wc,
                decentralized_counters: snap.decentralized_counters,
                debug_random_split_join: false,
            };
            let inner_table = Arc::new(EtsTable::with_options(
                to_heap_table_type(snap.table_type),
                snap.keypos_1based,
                Some(Arc::clone(&self.atoms)),
                heap_opts,
            )?);
            let base_ets_words = base_words(&inner_table);
            let (anchors, rows): (Vec<_>, Vec<_>) = snap
                .rows
                .into_iter()
                .partition(EtsTable::is_fixed_anchor_row);
            for row in rows {
                inner_table.insert_detached_row(row)?;
            }
            // A deleted key only exists under fixation, so the fixation count is
            // re-applied first: an unfixed insert would rehash its shard and
            // discard the markers already restored there.
            let total_fixes: usize = snap.fixation.processes.iter().map(|&(_, c)| c).sum();
            if !anchors.is_empty() && total_fixes == 0 {
                return Err(HeapErr::BadArg);
            }
            for _ in 0..total_fixes {
                inner_table.set_fixed(true);
            }
            for anchor in anchors {
                inner_table.restore_fixed_anchor(anchor)?;
            }
            let fixation_state = if total_fixes > 0 {
                CoreEtsFixationState {
                    processes: snap.fixation.processes,
                    total: total_fixes,
                    first_fix_unix_micros: snap.fixation.first_fix_unix_micros,
                    first_fix_monotonic_nanos: snap.fixation.first_fix_monotonic_nanos,
                }
            } else {
                CoreEtsFixationState::default()
            };
            let table = Arc::new(CoreEtsTable {
                id: TableId(snap.id_num),
                tid_ref_id: snap.tid_ref_id,
                table_type: snap.table_type,
                named_table: snap.named_table,
                keypos_1based: snap.keypos_1based,
                initial_private: snap.initial_private,
                read_concurrency: snap.read_concurrency,
                write_concurrency: snap.write_concurrency,
                compressed: snap.compressed,
                decentralized_counters: snap.decentralized_counters,
                atoms_ptr,
                base_ets_words,
                alive_in_registry: AtomicBool::new(true),
                registered_name_atom: AtomicU32::new(if snap.named_table {
                    snap.name_atom
                } else {
                    u32::MAX
                }),
                rename_seq: AtomicU64::new(0),
                owner_pid_raw: AtomicU64::new(snap.owner_pid.0),
                access_raw: AtomicU8::new(access_to_u8(snap.access)),
                metadata: RwLock::new(CoreEtsTableMetadata {
                    name_atom: snap.name_atom,
                    owner_pid: snap.owner_pid,
                    access: snap.access,
                    heir: snap.heir,
                }),
                fixation: Mutex::new(fixation_state),
                mutation_lock: RwLock::new(()),
                literal_ms_cache: RwLock::new(LiteralMsCache::default()),
                table: inner_table,
                super_users: Arc::clone(&self.super_users),
                quota_reservation,
            });
            built.push((snap.id_num, snap.named_table, snap.name_atom, table));
        }

        let old_tables: Vec<Arc<CoreEtsTable>> = {
            let mut guard = self
                .inner
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if built.len() > guard.max_tables as usize {
                return Err(HeapErr::SystemLimit);
            }
            let old_tables: Vec<Arc<CoreEtsTable>> = guard.tables.drain().map(|(_, t)| t).collect();
            guard.named.clear();
            guard.order.clear();
            for old in &old_tables {
                invalidate_retired_table(old);
            }
            guard.next_id = effective_next_id;
            for (id_num, named_table, name_atom, table) in built {
                if named_table {
                    guard.named.insert(name_atom, id_num);
                }
                guard.order.push(id_num);
                guard.tables.insert(id_num, table);
            }
            old_tables
        };
        drop(old_tables);
        Ok(())
    }
}

fn invalidate_retired_table(removed: &CoreEtsTable) {
    removed.quota_reservation.release();
    removed
        .alive_in_registry
        .store(false, AtomicOrdering::Release);
    removed
        .registered_name_atom
        .store(u32::MAX, AtomicOrdering::Release);
}

fn retire_table_entry_locked(guard: &mut CoreEtsRegistryInner, removed: &CoreEtsTable) {
    invalidate_retired_table(removed);
    if removed.named_table {
        let name = removed.name_atom();
        if guard.named.get(&name) == Some(&removed.id.0) {
            guard.named.remove(&name);
        }
    }
}

fn remove_table_indexes_locked(guard: &mut CoreEtsRegistryInner, removed: &CoreEtsTable) {
    retire_table_entry_locked(guard, removed);
    guard.order.retain(|&oid| oid != removed.id.0);
}

fn list_from_slice(heap: &mut HeapMut<'_>, items: &[RawWord]) -> RawWord {
    list_from_iter(heap, items.iter().copied())
}

fn list_from_iter(
    heap: &mut HeapMut<'_>,
    items: impl DoubleEndedIterator<Item = RawWord>,
) -> RawWord {
    let mut acc = RawWord::nil();
    for w in items.rev() {
        acc = heap.alloc_cons(w, acc);
    }
    acc
}

/// The match heads of match specification `ms_word`, `{Head, Guards, Body}`
/// clauses; empty for a term that is not such a list.
fn ms_heads(heap: &HeapMut<'_>, ms_word: RawWord) -> Vec<RawWord> {
    collect_proper_list(heap, ms_word)
        .unwrap_or_default()
        .into_iter()
        .filter_map(|clause| {
            let t = heap.object_tail(clause, TAG_TUPLE)?;
            (RawWord::header_payload(t.first()?.0) == 3).then(|| t[1])
        })
        .collect()
}

/// The key element of match head `head` (`db_getkey`), `None` when no object
/// can match it.
fn head_key(heap: &HeapMut<'_>, head: RawWord, keypos: usize) -> Option<RawWord> {
    let t = heap.object_tail(head, TAG_TUPLE)?;
    let arity = RawWord::header_payload(t.first()?.0);
    (keypos >= 1 && keypos <= arity).then(|| t[keypos])
}

/// How the heads of a match specification bound an ordered table's keys
/// (`ms_key_boundness` and `analyze_pattern` in `erl_db_tree.c`).
enum KeyBounds {
    Unbound,
    /// Partly bound keys: `least` can match the smallest key, `most` the largest.
    Partly {
        least: RawWord,
        most: RawWord,
    },
    Bound(RawWord),
    Impossible,
}

fn ordered_key_bounds(
    heap: &HeapMut<'_>,
    atoms: &AtomTable,
    heads: &[RawWord],
    keypos: usize,
) -> KeyBounds {
    // `ms_key_boundness` order: unbound < partly bound < bound < impossible.
    let mut boundness = 3u8;
    let mut least: Option<RawWord> = None;
    let mut most: Option<RawWord> = None;
    for &head in heads {
        let (b, key) = if is_ms_wildcard(heap, head, atoms) {
            (0, None)
        } else {
            match head_key(heap, head, keypos) {
                None => (3, None),
                Some(key) if ms_is_fully_bound(heap, key, atoms) => (2, Some(key)),
                Some(key) if !is_ms_wildcard(heap, key, atoms) && !ms_has_map(heap, key) => {
                    (1, Some(key))
                }
                Some(_) => (0, None),
            }
        };
        if let Some(key) = key {
            if least.is_none_or(|l| {
                partly_bound_can_match(heap, key, l, core::cmp::Ordering::Less, atoms)
            }) {
                least = Some(key);
            }
            if most.is_none_or(|m| {
                partly_bound_can_match(heap, key, m, core::cmp::Ordering::Greater, atoms)
            }) {
                most = Some(key);
            }
        }
        boundness = boundness.min(b);
    }
    match (boundness, least, most) {
        (3, ..) => KeyBounds::Impossible,
        (2, Some(l), Some(m)) if term_eq_exact_cross(heap, l, heap, m, Some(atoms)) => {
            KeyBounds::Bound(l)
        }
        (1 | 2, Some(least), Some(most)) => KeyBounds::Partly { least, most },
        _ => KeyBounds::Unbound,
    }
}

/// Which slots a hash select visits (`analyze_pattern` in `erl_db_hash.c`).
///
/// Non-wildcard heads without a key at the table's key position cannot match
/// any object and are ignored when choosing a plan.
enum HashKeyPlan {
    /// No head can match any object.
    NothingCanMatch,
    /// Every head that can match binds its key fully: only those keys' slots.
    Keys(Vec<RawWord>),
    /// Some head is a wildcard or leaves its key partly unbound.
    Scan,
}

fn hash_key_plan(
    heap: &HeapMut<'_>,
    atoms: &AtomTable,
    heads: &[RawWord],
    keypos: usize,
) -> HashKeyPlan {
    let mut keys = Vec::new();
    for &head in heads {
        if is_ms_wildcard(heap, head, atoms) {
            return HashKeyPlan::Scan;
        }
        match head_key(heap, head, keypos) {
            Some(key) if ms_is_fully_bound(heap, key, atoms) => keys.push(key),
            Some(_) => return HashKeyPlan::Scan,
            None => {}
        }
    }
    if keys.is_empty() {
        HashKeyPlan::NothingCanMatch
    } else {
        HashKeyPlan::Keys(keys)
    }
}

// ============================================================================
// Pure Heap Term Decoding & Match-Spec Static Helpers (Zero Bounds Panics, Zero Recursion)
// ============================================================================

#[inline(always)]
const fn bool_atom(b: bool) -> RawWord {
    if b {
        RawWord::atom(ATOM_TRUE)
    } else {
        RawWord::atom(ATOM_FALSE)
    }
}

#[inline]
fn end_of_table_word(atoms: &AtomTable) -> RawWord {
    RawWord::atom(atoms.intern("$end_of_table"))
}

#[inline(always)]
fn read_local_ref_id(heap: &HeapMut<'_>, w: RawWord) -> Option<u64> {
    let tail = heap.object_tail(w, TAG_BOXED)?;
    dreamvm_core_word::decode_vm_local_ref_id(tail.first()?.0, tail.get(1)?.0)
}

#[inline(always)]
fn is_ets_tab_handle(heap: &HeapMut<'_>, tab: RawWord) -> bool {
    tab.is_atom()
        || read_local_ref_id(heap, tab)
            .is_some_and(|id| (id & ETS_REF_KIND_MASK) == ETS_TID_REF_FLAG)
}

fn tuple_arity_in_heap(heap: &HeapMut<'_>, w: RawWord) -> Result<usize, HeapErr> {
    if w.0 == EMPTY_TUPLE_RAW {
        return Ok(0);
    }
    let tail = heap.object_tail(w, TAG_TUPLE).ok_or(HeapErr::BadArg)?;
    let hdr = tail.first().ok_or(HeapErr::BadArg)?.0;
    if (hdr & HDR_SUBTAG_MASK) != HDR_TUPLE {
        return Err(HeapErr::BadArg);
    }
    Ok(RawWord::header_payload(hdr))
}

fn validate_tuple_arity(heap: &HeapMut<'_>, w: RawWord, min_arity: usize) -> Result<(), HeapErr> {
    let tail = heap.object_tail(w, TAG_TUPLE).ok_or(HeapErr::BadArg)?;
    let hdr = tail.first().ok_or(HeapErr::BadArg)?.0;
    if (hdr & HDR_SUBTAG_MASK) != HDR_TUPLE {
        return Err(HeapErr::BadArg);
    }
    let arity = RawWord::header_payload(hdr);
    if min_arity > arity || tail.get(min_arity).is_none() {
        return Err(HeapErr::BadArg);
    }
    Ok(())
}

fn tuple_element_1based(
    heap: &HeapMut<'_>,
    w: RawWord,
    pos_1based: usize,
) -> Result<RawWord, HeapErr> {
    if pos_1based == 0 {
        return Err(HeapErr::BadArg);
    }
    let tail = heap.object_tail(w, TAG_TUPLE).ok_or(HeapErr::BadArg)?;
    let hdr = tail.first().ok_or(HeapErr::BadArg)?.0;
    if (hdr & HDR_SUBTAG_MASK) != HDR_TUPLE {
        return Err(HeapErr::BadArg);
    }
    let arity = RawWord::header_payload(hdr);
    if pos_1based > arity {
        return Err(HeapErr::BadArg);
    }
    tail.get(pos_1based).copied().ok_or(HeapErr::BadArg)
}

fn collect_proper_list(heap: &HeapMut<'_>, mut cur: RawWord) -> Result<Vec<RawWord>, HeapErr> {
    let mut out = Vec::new();
    while !cur.is_nil() {
        let tail = heap.object_tail(cur, TAG_CONS).ok_or(HeapErr::BadArg)?;
        let head = *tail.first().ok_or(HeapErr::BadArg)?;
        let next = *tail.get(1).ok_or(HeapErr::BadArg)?;
        out.push(head);
        cur = next;
    }
    Ok(out)
}

fn collect_validated_tuple_list(
    heap: &HeapMut<'_>,
    mut cur: RawWord,
    min_arity: usize,
) -> Result<Vec<RawWord>, HeapErr> {
    let mut out = Vec::new();
    while !cur.is_nil() {
        let tail = heap.object_tail(cur, TAG_CONS).ok_or(HeapErr::BadArg)?;
        let head = *tail.first().ok_or(HeapErr::BadArg)?;
        let next = *tail.get(1).ok_or(HeapErr::BadArg)?;
        validate_tuple_arity(heap, head, min_arity)?;
        out.push(head);
        cur = next;
    }
    Ok(out)
}

fn reverse_cons_list(heap: &mut HeapMut<'_>, list: RawWord) -> Result<RawWord, HeapErr> {
    let items = collect_proper_list(heap, list)?;
    let mut acc = RawWord::nil();
    for w in items {
        acc = heap.alloc_cons(w, acc);
    }
    Ok(acc)
}

fn patch_default_tuple_key(
    heap: &mut HeapMut<'_>,
    def_row: RawWord,
    keypos_1based: usize,
    key: RawWord,
) -> Result<RawWord, HeapErr> {
    if def_row.0 == EMPTY_TUPLE_RAW {
        return Err(HeapErr::BadArg);
    }
    let tail = heap
        .object_tail(def_row, TAG_TUPLE)
        .ok_or(HeapErr::BadArg)?;
    let hdr = tail.first().ok_or(HeapErr::BadArg)?.0;
    if (hdr & HDR_SUBTAG_MASK) != HDR_TUPLE {
        return Err(HeapErr::BadArg);
    }
    let arity = RawWord::header_payload(hdr);
    if keypos_1based == 0 || keypos_1based > arity {
        return Err(HeapErr::BadArg);
    }
    let elems_slice = tail.get(1..1 + arity).ok_or(HeapErr::BadArg)?;
    let mut patched = elems_slice.to_vec();
    let key_slot = patched.get_mut(keypos_1based - 1).ok_or(HeapErr::BadArg)?;
    *key_slot = key;
    Ok(heap.alloc_tuple(&patched))
}

fn patch_and_apply_default_tuple(
    heap: &mut HeapMut<'_>,
    def_row: RawWord,
    keypos_1based: usize,
    key: RawWord,
    updates: &[(usize, RawWord)],
) -> Result<RawWord, HeapErr> {
    if def_row.0 == EMPTY_TUPLE_RAW {
        return Err(HeapErr::BadArg);
    }
    let tail = heap
        .object_tail(def_row, TAG_TUPLE)
        .ok_or(HeapErr::BadArg)?;
    let hdr = tail.first().ok_or(HeapErr::BadArg)?.0;
    if (hdr & HDR_SUBTAG_MASK) != HDR_TUPLE {
        return Err(HeapErr::BadArg);
    }
    let arity = RawWord::header_payload(hdr);
    if keypos_1based == 0 || keypos_1based > arity {
        return Err(HeapErr::BadArg);
    }
    let elems_slice = tail.get(1..1 + arity).ok_or(HeapErr::BadArg)?;
    let mut patched = elems_slice.to_vec();
    let key_slot = patched.get_mut(keypos_1based - 1).ok_or(HeapErr::BadArg)?;
    *key_slot = key;
    for &(pos, val) in updates {
        if pos == 0 || pos > arity {
            set_ets_cause("position");
            return Err(HeapErr::BadArg);
        }
        patched[pos - 1] = val;
    }
    Ok(heap.alloc_tuple(&patched))
}

fn parse_ets_new_options(
    heap: &mut HeapMut<'_>,
    atoms: &AtomTable,
    opts_word: RawWord,
) -> Result<CoreEtsCreateOptions, HeapErr> {
    let mut opts = CoreEtsCreateOptions::default();
    let mut implicit_dc = false;
    let mut explicit_dc: Option<bool> = None;
    let list = collect_proper_list(heap, opts_word)?;
    for opt in list {
        if let Some(a_id) = opt.as_atom() {
            let name = atoms.resolve(a_id).ok_or(HeapErr::BadArg)?;
            match name.as_str() {
                // OTP `erl_db.c::ets_new_2` treats default `set` and `protected` atoms as no-ops.
                "set" | "protected" => {}
                "ordered_set" => {
                    implicit_dc = true;
                    opts.table_type = TableType::OrderedSet;
                }
                "bag" => opts.table_type = TableType::Bag,
                "duplicate_bag" => opts.table_type = TableType::DuplicateBag,
                "named_table" => opts.named_table = true,
                "public" => opts.access = AccessMode::Public,
                "private" => opts.access = AccessMode::Private,
                "compressed" => opts.compressed = true,
                _ => return Err(HeapErr::BadArg),
            }
            continue;
        }
        let tail = heap.object_tail(opt, TAG_TUPLE).ok_or(HeapErr::BadArg)?;
        let hdr = tail.first().ok_or(HeapErr::BadArg)?.0;
        if (hdr & HDR_SUBTAG_MASK) != HDR_TUPLE {
            return Err(HeapErr::BadArg);
        }
        let arity = RawWord::header_payload(hdr);
        let key_atom = tail
            .get(1)
            .and_then(|w| w.as_atom())
            .ok_or(HeapErr::BadArg)?;
        let key_name = atoms.resolve(key_atom).ok_or(HeapErr::BadArg)?;
        match (key_name.as_str(), arity) {
            ("keypos", 2) => {
                let kp = tail
                    .get(2)
                    .and_then(|w| w.as_small())
                    .filter(|&p| p >= 1)
                    .ok_or(HeapErr::BadArg)?;
                opts.keypos_1based = kp as usize;
            }
            ("read_concurrency", 2) => {
                let val = *tail.get(2).ok_or(HeapErr::BadArg)?;
                opts.read_concurrency = parse_bool_atom(val)?;
            }
            ("decentralized_counters", 2) => {
                let val = *tail.get(2).ok_or(HeapErr::BadArg)?;
                explicit_dc = Some(parse_bool_atom(val)?);
            }
            ("write_concurrency", 2) => {
                let val = *tail.get(2).ok_or(HeapErr::BadArg)?;
                let wc = parse_write_concurrency(heap, atoms, val)?;
                match wc {
                    WriteConcurrency::Auto | WriteConcurrency::ExplicitLocks(_) => {
                        implicit_dc = true;
                    }
                    WriteConcurrency::On => {
                        if opts.table_type != TableType::OrderedSet {
                            implicit_dc = false;
                        }
                    }
                    WriteConcurrency::Off => {}
                }
                opts.write_concurrency = wc;
            }
            ("heir", 2) => {
                let val = *tail.get(2).ok_or(HeapErr::BadArg)?;
                if let Some(val_atom) = val.as_atom() {
                    if atoms.resolve(val_atom).as_deref() != Some("none") {
                        return Err(HeapErr::BadArg);
                    }
                    opts.heir = None;
                    opts.silent_heir = None;
                } else if val.as_pid().is_some() {
                    opts.heir = None;
                    opts.silent_heir = Some(val);
                } else {
                    return Err(HeapErr::BadArg);
                }
            }
            ("heir", 3) => {
                let heir_pid = *tail.get(2).ok_or(HeapErr::BadArg)?;
                if heir_pid.as_pid().is_none() {
                    return Err(HeapErr::BadArg);
                }
                let heir_data = *tail.get(3).ok_or(HeapErr::BadArg)?;
                let detached = DetachedRow::from_heap_mut(heap, heir_data)?;
                opts.silent_heir = None;
                opts.heir = Some((heir_pid, detached));
            }
            _ => return Err(HeapErr::BadArg),
        }
    }
    opts.decentralized_counters = explicit_dc.unwrap_or(implicit_dc);
    Ok(opts)
}

#[inline(always)]
fn parse_bool_atom(w: RawWord) -> Result<bool, HeapErr> {
    if w == RawWord::atom(ATOM_TRUE) {
        Ok(true)
    } else if w == RawWord::atom(ATOM_FALSE) {
        Ok(false)
    } else {
        Err(HeapErr::BadArg)
    }
}

fn parse_write_concurrency(
    heap: &HeapMut<'_>,
    atoms: &AtomTable,
    w: RawWord,
) -> Result<WriteConcurrency, HeapErr> {
    if let Some(a_id) = w.as_atom() {
        return match atoms.resolve(a_id).as_deref() {
            Some("false") => Ok(WriteConcurrency::Off),
            Some("true") => Ok(WriteConcurrency::On),
            Some("auto") => Ok(WriteConcurrency::Auto),
            _ => Err(HeapErr::BadArg),
        };
    }
    let tail = heap.object_tail(w, TAG_TUPLE).ok_or(HeapErr::BadArg)?;
    let hdr = tail.first().ok_or(HeapErr::BadArg)?.0;
    if (hdr & HDR_SUBTAG_MASK) != HDR_TUPLE || RawWord::header_payload(hdr) != 2 {
        return Err(HeapErr::BadArg);
    }
    let tag_atom = tail
        .get(1)
        .and_then(|x| x.as_atom())
        .ok_or(HeapErr::BadArg)?;
    if atoms.resolve(tag_atom).as_deref() != Some("debug_hash_fixed_number_of_locks") {
        return Err(HeapErr::BadArg);
    }
    let n = tail
        .get(2)
        .and_then(|x| x.as_small())
        .filter(|&v| (1..=i64::from(MAX_EXPLICIT_LOCKS)).contains(&v))
        .ok_or(HeapErr::BadArg)?;
    Ok(WriteConcurrency::ExplicitLocks(reduce_explicit_locks(
        n as u32,
    )))
}

fn lookup_first_row_in_heap(
    table: &EtsTable,
    heap: &mut HeapMut<'_>,
    key: RawWord,
) -> Option<RawWord> {
    let found = table.lookup_in_heap(heap, key);
    heap.object_tail(found, TAG_CONS)
        .and_then(|c| c.first().copied())
}

fn parse_element_updates_against_arity(
    heap: &HeapMut<'_>,
    spec: RawWord,
    keypos_1based: usize,
    target_arity: usize,
) -> Result<Vec<(usize, RawWord)>, HeapErr> {
    if heap.object_tail(spec, TAG_TUPLE).is_some() {
        return Ok(vec![parse_pos_val_pair_against_arity(
            heap,
            spec,
            keypos_1based,
            target_arity,
        )?]);
    }
    if spec.is_nil() {
        return Ok(Vec::new());
    }
    if heap.object_tail(spec, TAG_CONS).is_none() {
        return Err(HeapErr::BadArg);
    }
    let mut out = Vec::new();
    let mut cur = spec;
    while let Some(pair) = heap.object_tail(cur, TAG_CONS) {
        let head = *pair.first().ok_or(HeapErr::BadArg)?;
        let tail = *pair.get(1).ok_or(HeapErr::BadArg)?;
        out.push(parse_pos_val_pair_against_arity(
            heap,
            head,
            keypos_1based,
            target_arity,
        )?);
        cur = tail;
    }
    if !cur.is_nil() {
        return Err(HeapErr::BadArg);
    }
    Ok(out)
}

fn parse_pos_val_pair_against_arity(
    heap: &HeapMut<'_>,
    w: RawWord,
    keypos_1based: usize,
    target_arity: usize,
) -> Result<(usize, RawWord), HeapErr> {
    let tail = heap.object_tail(w, TAG_TUPLE).ok_or(HeapErr::BadArg)?;
    let hdr = tail.first().ok_or(HeapErr::BadArg)?.0;
    if (hdr & HDR_SUBTAG_MASK) != HDR_TUPLE || RawWord::header_payload(hdr) != 2 {
        return Err(HeapErr::BadArg);
    }
    let pos = tail
        .get(1)
        .and_then(|x| x.as_small())
        .ok_or(HeapErr::BadArg)?;
    if usize::try_from(pos).ok() == Some(keypos_1based) {
        set_ets_cause("keypos");
        return Err(HeapErr::BadArg);
    }
    if pos < 1 || (pos as usize) > target_arity {
        set_ets_cause("position");
        return Err(HeapErr::BadArg);
    }
    let val = *tail.get(2).ok_or(HeapErr::BadArg)?;
    Ok((pos as usize, val))
}

fn parse_pos_val_pair(heap: &HeapMut<'_>, w: RawWord) -> Result<(usize, RawWord), HeapErr> {
    let tail = heap.object_tail(w, TAG_TUPLE).ok_or(HeapErr::BadArg)?;
    let hdr = tail.first().ok_or(HeapErr::BadArg)?.0;
    if (hdr & HDR_SUBTAG_MASK) != HDR_TUPLE || RawWord::header_payload(hdr) != 2 {
        return Err(HeapErr::BadArg);
    }
    let pos = tail
        .get(1)
        .and_then(|x| x.as_small())
        .filter(|&p| p >= 1)
        .ok_or(HeapErr::BadArg)?;
    let val = *tail.get(2).ok_or(HeapErr::BadArg)?;
    Ok((pos as usize, val))
}

fn try_parse_fast_counter_op(
    heap: &HeapMut<'_>,
    op_word: RawWord,
    keypos_1based: usize,
    default_pos: usize,
) -> Option<CounterOp> {
    if dreamvm_core_heap::bigint::is_integer_in_heap(heap, op_word) {
        return Some(CounterOp::incr(default_pos, op_word));
    }
    let tail = heap.object_tail(op_word, TAG_TUPLE)?;
    let hdr = tail.first()?.0;
    if (hdr & HDR_SUBTAG_MASK) != HDR_TUPLE {
        return None;
    }
    let pos = tail.get(1)?.as_small()?;
    if pos < 1 || (pos as usize) == keypos_1based {
        return None;
    }
    let pos_1based = pos as usize;
    match RawWord::header_payload(hdr) {
        2 => {
            let incr = *tail.get(2)?;
            dreamvm_core_heap::bigint::is_integer_in_heap(heap, incr)
                .then_some(CounterOp::incr(pos_1based, incr))
        }
        4 => {
            let incr = *tail.get(2)?;
            let thresh = *tail.get(3)?;
            let set_v = *tail.get(4)?;
            (dreamvm_core_heap::bigint::is_integer_in_heap(heap, incr)
                && dreamvm_core_heap::bigint::is_integer_in_heap(heap, thresh)
                && dreamvm_core_heap::bigint::is_integer_in_heap(heap, set_v))
            .then_some(CounterOp::with_threshold(pos_1based, incr, thresh, set_v))
        }
        _ => None,
    }
}

/// Validates and parses `ets:update_counter` operations left-to-right cell-by-cell
/// against `target_row` in OTP `erl_db.c` order: tuple/integer operands, then `keypos`,
/// then `position`, then target integer field.
#[inline]
fn reserve_ets_quota_bytes(
    est: usize,
) -> Result<Option<dreamvm_core_heap::quota::OwnedQuotaReservation>, HeapErr> {
    if !dreamvm_core_heap::quota::has_active_isolate_quota() {
        return Ok(None);
    }
    match dreamvm_core_heap::quota::with_current_isolate_quota(|acct| {
        acct.try_reserve_ets_bytes(est)
    }) {
        Some(Some(guard)) => Ok(Some(guard)),
        Some(None) => Err(HeapErr::SystemLimit),
        None => Ok(None),
    }
}

fn parse_counter_ops_syntax(
    heap: &HeapMut<'_>,
    op_arg: RawWord,
    keypos_1based: usize,
    default_pos: usize,
) -> Result<(Vec<CounterOp>, bool), HeapErr> {
    if op_arg.is_nil() {
        return Ok((Vec::new(), true));
    }
    if heap.object_tail(op_arg, TAG_CONS).is_some() {
        let mut ops = Vec::new();
        let mut cur = op_arg;
        while let Some(pair) = heap.object_tail(cur, TAG_CONS) {
            let head = *pair.first().ok_or(HeapErr::BadArg)?;
            let tail = *pair.get(1).ok_or(HeapErr::BadArg)?;
            ops.push(parse_one_counter_op_syntax(
                heap,
                head,
                keypos_1based,
                default_pos,
                false,
            )?);
            cur = tail;
        }
        if !cur.is_nil() {
            return Err(HeapErr::BadArg);
        }
        Ok((ops, true))
    } else {
        Ok((
            vec![parse_one_counter_op_syntax(
                heap,
                op_arg,
                keypos_1based,
                default_pos,
                true,
            )?],
            false,
        ))
    }
}

fn parse_one_counter_op_syntax(
    heap: &HeapMut<'_>,
    op_word: RawWord,
    keypos_1based: usize,
    default_pos: usize,
    allow_bare_int: bool,
) -> Result<CounterOp, HeapErr> {
    if allow_bare_int && dreamvm_core_heap::bigint::is_integer_in_heap(heap, op_word) {
        return Ok(CounterOp::incr(default_pos, op_word));
    }
    let tail = heap
        .object_tail(op_word, TAG_TUPLE)
        .ok_or(HeapErr::BadArg)?;
    let hdr = tail.first().ok_or(HeapErr::BadArg)?.0;
    if (hdr & HDR_SUBTAG_MASK) != HDR_TUPLE {
        return Err(HeapErr::BadArg);
    }
    let (pos_word, incr, thresh_set) = match RawWord::header_payload(hdr) {
        2 => {
            let pos_w = *tail.get(1).ok_or(HeapErr::BadArg)?;
            let incr = *tail.get(2).ok_or(HeapErr::BadArg)?;
            if !dreamvm_core_heap::bigint::is_integer_in_heap(heap, incr) {
                return Err(HeapErr::BadArg);
            }
            (pos_w, incr, None)
        }
        4 => {
            let pos_w = *tail.get(1).ok_or(HeapErr::BadArg)?;
            let incr = *tail.get(2).ok_or(HeapErr::BadArg)?;
            let thresh = *tail.get(3).ok_or(HeapErr::BadArg)?;
            let set_v = *tail.get(4).ok_or(HeapErr::BadArg)?;
            if !dreamvm_core_heap::bigint::is_integer_in_heap(heap, incr)
                || !dreamvm_core_heap::bigint::is_integer_in_heap(heap, thresh)
                || !dreamvm_core_heap::bigint::is_integer_in_heap(heap, set_v)
            {
                return Err(HeapErr::BadArg);
            }
            (pos_w, incr, Some((thresh, set_v)))
        }
        _ => return Err(HeapErr::BadArg),
    };
    let pos = pos_word.as_small().ok_or(HeapErr::BadArg)?;
    if usize::try_from(pos).ok() == Some(keypos_1based) {
        set_ets_cause("keypos");
        return Err(HeapErr::BadArg);
    }
    if pos < 1 {
        set_ets_cause("position");
        return Err(HeapErr::BadArg);
    }
    let pos_1based = pos as usize;
    Ok(match thresh_set {
        Some((thresh, set_v)) => CounterOp::with_threshold(pos_1based, incr, thresh, set_v),
        None => CounterOp::incr(pos_1based, incr),
    })
}

fn parse_counter_ops_against_row(
    heap: &HeapMut<'_>,
    op_arg: RawWord,
    keypos_1based: usize,
    default_pos: usize,
    target_row: RawWord,
) -> Result<(Vec<CounterOp>, bool), HeapErr> {
    let target_arity = tuple_arity_in_heap(heap, target_row)?;
    if op_arg.is_nil() {
        return Ok((Vec::new(), true));
    }
    if heap.object_tail(op_arg, TAG_CONS).is_some() {
        let mut ops = Vec::new();
        let mut cur = op_arg;
        while let Some(pair) = heap.object_tail(cur, TAG_CONS) {
            let head = *pair.first().ok_or(HeapErr::BadArg)?;
            let tail = *pair.get(1).ok_or(HeapErr::BadArg)?;
            ops.push(parse_one_counter_op_against_row(
                heap,
                head,
                keypos_1based,
                default_pos,
                target_row,
                target_arity,
                false,
            )?);
            cur = tail;
        }
        if !cur.is_nil() {
            return Err(HeapErr::BadArg);
        }
        Ok((ops, true))
    } else {
        Ok((
            vec![parse_one_counter_op_against_row(
                heap,
                op_arg,
                keypos_1based,
                default_pos,
                target_row,
                target_arity,
                true,
            )?],
            false,
        ))
    }
}

fn parse_one_counter_op_against_row(
    heap: &HeapMut<'_>,
    op_word: RawWord,
    keypos_1based: usize,
    default_pos: usize,
    target_row: RawWord,
    target_arity: usize,
    allow_bare_int: bool,
) -> Result<CounterOp, HeapErr> {
    let op =
        parse_one_counter_op_syntax(heap, op_word, keypos_1based, default_pos, allow_bare_int)?;
    if op.pos_1based > target_arity {
        set_ets_cause("position");
        return Err(HeapErr::BadArg);
    }
    let elem = tuple_element_1based(heap, target_row, op.pos_1based)?;
    if !dreamvm_core_heap::bigint::is_integer_in_heap(heap, elem) {
        return Err(HeapErr::BadArg);
    }
    Ok(op)
}

fn compile_pattern_ms(
    heap: &mut HeapMut<'_>,
    atoms: &AtomTable,
    pattern: RawWord,
    body_atom_name: &str,
) -> Result<CompiledMatchSpec, HeapErr> {
    let body_atom = RawWord::atom(atoms.intern(body_atom_name));
    let body_list = heap.alloc_cons(body_atom, RawWord::nil());
    let clause = heap.alloc_tuple(&[pattern, RawWord::nil(), body_list]);
    let ms_word = heap.alloc_cons(clause, RawWord::nil());
    CompiledMatchSpec::compile_from_heap(heap, atoms, ms_word)
}

/// Whether `name` is a match-spec variable `'$N'`, by the same rule as the
/// match-spec linter, so key preservation and compilation agree on `'$300'`.
fn is_match_var_name(name: &str) -> bool {
    dreamvm_core_heap::match_spec::lint::variable_number(name).is_some()
}

/// Whether `w` holds no `'_'` or `'$N'` variable inside atoms, lists and tuples.
///
/// Maps are not descended: callers reject map-bearing replacement keys
/// before asking, as `db_match_eq_body` in `erl_db_util.c` does.
fn pattern_has_no_match_vars(heap: &HeapMut<'_>, atoms: &AtomTable, w: RawWord) -> bool {
    let mut stack = vec![w];
    while let Some(cur) = stack.pop() {
        if let Some(a_id) = cur.as_atom()
            && let Some(name) = atoms.resolve(a_id)
            && (name == "_" || is_match_var_name(&name))
        {
            return false;
        }
        if let Some(pair) = heap.object_tail(cur, TAG_CONS) {
            if let (Some(&h), Some(&t)) = (pair.first(), pair.get(1)) {
                stack.push(t);
                stack.push(h);
            }
            continue;
        }
        if let Some(tail) = heap.object_tail(cur, TAG_TUPLE)
            && let Some(&hdr_w) = tail.first()
            && (hdr_w.0 & HDR_SUBTAG_MASK) == HDR_TUPLE
        {
            let arity = RawWord::header_payload(hdr_w.0);
            if let Some(elems) = tail.get(1..1 + arity) {
                for &e in elems {
                    stack.push(e);
                }
            }
        }
    }
    true
}

fn is_element_keypos_whole_row(
    heap: &HeapMut<'_>,
    atoms: &AtomTable,
    expr: RawWord,
    keypos_1based: usize,
) -> bool {
    let Some(tail) = heap.object_tail(expr, TAG_TUPLE) else {
        return false;
    };
    let Some(&hdr_w) = tail.first() else {
        return false;
    };
    if (hdr_w.0 & HDR_SUBTAG_MASK) != HDR_TUPLE || RawWord::header_payload(hdr_w.0) != 3 {
        return false;
    }
    let Some(op_id) = tail.get(1).and_then(|w| w.as_atom()) else {
        return false;
    };
    if atoms.resolve(op_id).as_deref() != Some("element") {
        return false;
    }
    let Some(pos) = tail.get(2).and_then(|w| w.as_small()) else {
        return false;
    };
    if pos <= 0 || (pos as usize) != keypos_1based {
        return false;
    }
    let Some(target_id) = tail.get(3).and_then(|w| w.as_atom()) else {
        return false;
    };
    atoms.resolve(target_id).as_deref() == Some("$_")
}

fn expr_is_const_literal(heap: &HeapMut<'_>, atoms: &AtomTable, expr: RawWord) -> Option<RawWord> {
    if expr.is_nil() || expr.0 == EMPTY_TUPLE_RAW {
        return Some(expr);
    }
    if let Some(a_id) = expr.as_atom() {
        let name = atoms.resolve(a_id)?;
        if name == "$_" || name == "$$" || is_match_var_name(&name) {
            return None;
        }
        return Some(expr);
    }
    if let Some(tail) = heap.object_tail(expr, TAG_TUPLE)
        && let Some(&hdr_w) = tail.first()
        && (hdr_w.0 & HDR_SUBTAG_MASK) == HDR_TUPLE
    {
        let arity = RawWord::header_payload(hdr_w.0);
        if arity == 2
            && let Some(op_id) = tail.get(1).and_then(|w| w.as_atom())
            && atoms.resolve(op_id).as_deref() == Some("const")
        {
            return tail.get(2).copied();
        }
        return None;
    }
    if heap.object_tail(expr, TAG_CONS).is_some() {
        return None;
    }
    Some(expr)
}

/// Iteratively verifies (`0` recursion) that `body_expr` constructs a key value
/// structurally identical (`=:=`) to `head_pat`, supporting nested tuples/lists
/// containing bound match variables (`$1..$99`) as well as `{const, ...}` literals.
fn head_pat_matches_body_expr_exact(
    heap: &HeapMut<'_>,
    atoms: &AtomTable,
    head_pat: RawWord,
    body_expr: RawWord,
) -> bool {
    let mut stack: Vec<(RawWord, RawWord)> = vec![(head_pat, body_expr)];
    while let Some((hp, be)) = stack.pop() {
        if let Some(a_id) = hp.as_atom()
            && let Some(name) = atoms.resolve(a_id)
        {
            if name == "_" {
                return false;
            }
            if is_match_var_name(&name) {
                if hp == be {
                    continue;
                }
                return false;
            }
        }
        if let Some(const_lit) = expr_is_const_literal(heap, atoms, be) {
            if pattern_has_no_match_vars(heap, atoms, hp)
                && beam_eq_exact_in_heap(heap, Some(atoms), hp, const_lit)
            {
                continue;
            }
            return false;
        }
        if hp.0 == EMPTY_TUPLE_RAW {
            let Some(b_tail) = heap.object_tail(be, TAG_TUPLE) else {
                return false;
            };
            let Some(&b_hdr) = b_tail.first() else {
                return false;
            };
            if (b_hdr.0 & HDR_SUBTAG_MASK) == HDR_TUPLE
                && RawWord::header_payload(b_hdr.0) == 1
                && b_tail.get(1).is_some_and(|w| w.0 == EMPTY_TUPLE_RAW)
            {
                continue;
            }
            return false;
        }
        if let Some(h_pair) = heap.object_tail(hp, TAG_CONS) {
            let Some(b_pair) = heap.object_tail(be, TAG_CONS) else {
                return false;
            };
            let (Some(&hh), Some(&ht), Some(&bh), Some(&bt)) =
                (h_pair.first(), h_pair.get(1), b_pair.first(), b_pair.get(1))
            else {
                return false;
            };
            stack.push((ht, bt));
            stack.push((hh, bh));
            continue;
        }
        if let Some(h_tail) = heap.object_tail(hp, TAG_TUPLE) {
            let Some(&h_hdr) = h_tail.first() else {
                return false;
            };
            if (h_hdr.0 & HDR_SUBTAG_MASK) != HDR_TUPLE {
                return false;
            }
            let arity = RawWord::header_payload(h_hdr.0);
            let Some(h_elems) = h_tail.get(1..1 + arity) else {
                return false;
            };

            let Some(b_outer) = heap.object_tail(be, TAG_TUPLE) else {
                return false;
            };
            let Some(&b_outer_hdr) = b_outer.first() else {
                return false;
            };
            if (b_outer_hdr.0 & HDR_SUBTAG_MASK) != HDR_TUPLE
                || RawWord::header_payload(b_outer_hdr.0) != 1
            {
                return false;
            }
            let Some(&b_inner_w) = b_outer.get(1) else {
                return false;
            };
            let Some(b_inner) = heap.object_tail(b_inner_w, TAG_TUPLE) else {
                return false;
            };
            let Some(&b_inner_hdr) = b_inner.first() else {
                return false;
            };
            if (b_inner_hdr.0 & HDR_SUBTAG_MASK) != HDR_TUPLE
                || RawWord::header_payload(b_inner_hdr.0) != arity
            {
                return false;
            }
            let Some(b_elems) = b_inner.get(1..1 + arity) else {
                return false;
            };
            for (&he, &be_i) in h_elems.iter().zip(b_elems.iter()).rev() {
                stack.push((he, be_i));
            }
            continue;
        }
        return false;
    }
    true
}

/// Whether `w` holds a map anywhere. `db_match_eq_body` refuses a body key with a
/// map in it, since the matched map may hold other pairs.
fn contains_map(heap: &HeapMut<'_>, w: RawWord) -> bool {
    let mut pending = vec![w];
    while let Some(w) = pending.pop() {
        if let Some(cell) = heap.object_tail(w, TAG_CONS).and_then(|c| c.get(..2)) {
            pending.extend_from_slice(cell);
        } else if let Some(tail) = heap.object_tail(w, TAG_TUPLE) {
            let arity = tail.first().map_or(0, |h| RawWord::header_payload(h.0));
            pending.extend_from_slice(tail.get(1..1 + arity).unwrap_or(&[]));
        } else if heap
            .object_tail(w, TAG_BOXED)
            .and_then(|t| t.first())
            .is_some_and(|h| {
                matches!(
                    h.0 & HDR_SUBTAG_MASK,
                    dreamvm_core_word::HDR_FLATMAP | dreamvm_core_word::HDR_HAMT_NODE
                )
            })
        {
            return true;
        }
    }
    false
}

fn validate_select_replace_keeps_key(
    heap: &HeapMut<'_>,
    atoms: &AtomTable,
    keypos_1based: usize,
    ms_word: RawWord,
) -> Result<(), HeapErr> {
    let clauses = collect_proper_list(heap, ms_word)?;
    if clauses.is_empty() {
        return Ok(());
    }
    for clause_w in clauses {
        let tail = heap
            .object_tail(clause_w, TAG_TUPLE)
            .ok_or(HeapErr::BadArg)?;
        let hdr = tail.first().ok_or(HeapErr::BadArg)?.0;
        if (hdr & HDR_SUBTAG_MASK) != HDR_TUPLE || RawWord::header_payload(hdr) != 3 {
            return Err(HeapErr::BadArg);
        }
        let head_w = *tail.get(1).ok_or(HeapErr::BadArg)?;
        let guards_w = *tail.get(2).ok_or(HeapErr::BadArg)?;
        let body_w = *tail.get(3).ok_or(HeapErr::BadArg)?;
        let _ = collect_proper_list(heap, guards_w)?;
        let body = collect_proper_list(heap, body_w)?;
        // OTP `db_match_eq_body` (`erl_db_util.c`) requires exactly one body expression.
        let [only_body] = body.as_slice() else {
            return Err(HeapErr::BadArg);
        };
        let last_body = *only_body;

        if let Some(a_id) = last_body.as_atom()
            && atoms.resolve(a_id).as_deref() == Some("$_")
        {
            continue;
        }

        // Any non-`'$_'` replacement requires a key-bearing head tuple before admitting
        // constant-tuple or projected-key (`{element, KeyPos, '$_'}`) constructions.
        let head_key = tuple_element_1based(heap, head_w, keypos_1based)?;

        if let Some(const_val) = expr_is_const_literal(heap, atoms, last_body)
            && heap.object_tail(const_val, TAG_TUPLE).is_some()
        {
            let body_key = tuple_element_1based(heap, const_val, keypos_1based)?;
            if contains_map(heap, body_key)
                || !pattern_has_no_match_vars(heap, atoms, head_key)
                || !beam_eq_exact_in_heap(heap, Some(atoms), head_key, body_key)
            {
                return Err(HeapErr::BadArg);
            }
            continue;
        }

        let b_tail = heap
            .object_tail(last_body, TAG_TUPLE)
            .ok_or(HeapErr::BadArg)?;
        let b_hdr = b_tail.first().ok_or(HeapErr::BadArg)?.0;
        if (b_hdr & HDR_SUBTAG_MASK) != HDR_TUPLE || RawWord::header_payload(b_hdr) != 1 {
            return Err(HeapErr::BadArg);
        }
        let inner_tup = *b_tail.get(1).ok_or(HeapErr::BadArg)?;
        let body_key_expr = tuple_element_1based(heap, inner_tup, keypos_1based)?;

        if is_element_keypos_whole_row(heap, atoms, body_key_expr, keypos_1based) {
            continue;
        }

        if !contains_map(heap, body_key_expr)
            && head_pat_matches_body_expr_exact(heap, atoms, head_key, body_key_expr)
        {
            continue;
        }
        return Err(HeapErr::BadArg);
    }
    Ok(())
}

fn build_select_replace_pair_ms(
    heap: &mut HeapMut<'_>,
    atoms: &AtomTable,
    ms_word: RawWord,
) -> Result<RawWord, HeapErr> {
    let clauses = collect_proper_list(heap, ms_word)?;
    let whole_row_atom = RawWord::atom(atoms.intern("$_"));
    let mut new_clauses = Vec::with_capacity(clauses.len());
    for clause_w in clauses {
        let tail = heap
            .object_tail(clause_w, TAG_TUPLE)
            .ok_or(HeapErr::BadArg)?;
        let head_w = *tail.get(1).ok_or(HeapErr::BadArg)?;
        let guards_w = *tail.get(2).ok_or(HeapErr::BadArg)?;
        let body_w = *tail.get(3).ok_or(HeapErr::BadArg)?;
        let mut body = collect_proper_list(heap, body_w)?;
        let last_body = body.pop().ok_or(HeapErr::BadArg)?;
        let pair_inner = heap.alloc_tuple2(whole_row_atom, last_body);
        let pair_escaped = heap.alloc_tuple(&[pair_inner]);
        body.push(pair_escaped);
        let mut new_body_list = RawWord::nil();
        for b in body.into_iter().rev() {
            new_body_list = heap.alloc_cons(b, new_body_list);
        }
        new_clauses.push(heap.alloc_tuple(&[head_w, guards_w, new_body_list]));
    }
    let mut out = RawWord::nil();
    for c in new_clauses.into_iter().rev() {
        out = heap.alloc_cons(c, out);
    }
    Ok(out)
}

/// Iteratively (`0` recursion) rewrites a validated standalone MatchSpec `[{Head, Guards, Body}]`
/// into `[{ {Head}, Guards', Body' }]` where `'$_'` outside `{const, ...}` becomes
/// `{element, 1, '$_'}`, enabling `ets:match_spec_run_r/3` over arbitrary non-tuple terms.
fn rewrite_ms_for_tuple1_eval(
    heap: &mut HeapMut<'_>,
    atoms: &AtomTable,
    ms_word: RawWord,
) -> Result<RawWord, HeapErr> {
    let clauses = collect_proper_list(heap, ms_word)?;
    let elem_atom = RawWord::atom(atoms.intern("element"));
    let whole_atom = RawWord::atom(atoms.intern("$_"));
    let repl_whole = heap.alloc_tuple(&[elem_atom, RawWord::small(1), whole_atom]);

    let mut out_clauses = Vec::with_capacity(clauses.len());
    for clause_w in clauses {
        let (head_w, guards_w, body_w) = {
            let tail = heap
                .object_tail(clause_w, TAG_TUPLE)
                .ok_or(HeapErr::BadArg)?;
            (
                *tail.get(1).ok_or(HeapErr::BadArg)?,
                *tail.get(2).ok_or(HeapErr::BadArg)?,
                *tail.get(3).ok_or(HeapErr::BadArg)?,
            )
        };
        let wrapped_head = heap.alloc_tuple(&[head_w]);
        let guards = collect_proper_list(heap, guards_w)?;
        let body = collect_proper_list(heap, body_w)?;

        let mut new_guards = Vec::with_capacity(guards.len());
        for g in guards {
            new_guards.push(rewrite_expr_whole_row_iter(heap, atoms, g, repl_whole)?);
        }
        let mut new_body = Vec::with_capacity(body.len());
        for b in body {
            new_body.push(rewrite_expr_whole_row_iter(heap, atoms, b, repl_whole)?);
        }

        let mut g_list = RawWord::nil();
        for g in new_guards.into_iter().rev() {
            g_list = heap.alloc_cons(g, g_list);
        }
        let mut b_list = RawWord::nil();
        for b in new_body.into_iter().rev() {
            b_list = heap.alloc_cons(b, b_list);
        }
        out_clauses.push(heap.alloc_tuple(&[wrapped_head, g_list, b_list]));
    }

    let mut out = RawWord::nil();
    for c in out_clauses.into_iter().rev() {
        out = heap.alloc_cons(c, out);
    }
    Ok(out)
}

fn rewrite_expr_whole_row_iter(
    heap: &mut HeapMut<'_>,
    atoms: &AtomTable,
    root: RawWord,
    repl_whole: RawWord,
) -> Result<RawWord, HeapErr> {
    enum Step {
        Visit(RawWord),
        MakeCons,
        MakeEscapedTuple(usize),
        MakeOpTuple(RawWord, usize),
        MakeMap(usize),
    }

    let mut stack = vec![Step::Visit(root)];
    let mut vals: Vec<RawWord> = Vec::new();

    while let Some(step) = stack.pop() {
        match step {
            Step::Visit(w) => {
                if let Some(a_id) = w.as_atom()
                    && atoms.resolve(a_id).as_deref() == Some("$_")
                {
                    vals.push(repl_whole);
                    continue;
                }
                if let Some(pair) = heap.object_tail(w, TAG_CONS) {
                    let h = *pair.first().ok_or(HeapErr::BadArg)?;
                    let t = *pair.get(1).ok_or(HeapErr::BadArg)?;
                    stack.push(Step::MakeCons);
                    stack.push(Step::Visit(t));
                    stack.push(Step::Visit(h));
                    continue;
                }
                if let Some(tail) = heap.object_tail(w, TAG_TUPLE) {
                    let hdr = tail.first().ok_or(HeapErr::BadArg)?.0;
                    if (hdr & HDR_SUBTAG_MASK) != HDR_TUPLE {
                        vals.push(w);
                        continue;
                    }
                    let arity = RawWord::header_payload(hdr);
                    let elems = tail.get(1..1 + arity).ok_or(HeapErr::BadArg)?.to_vec();
                    if let [only_inner] = elems.as_slice() {
                        let inner = *only_inner;
                        if inner.0 == EMPTY_TUPLE_RAW {
                            vals.push(w);
                            continue;
                        }
                        if let Some(i_tail) = heap.object_tail(inner, TAG_TUPLE)
                            && let Some(&i_hdr) = i_tail.first()
                            && (i_hdr.0 & HDR_SUBTAG_MASK) == HDR_TUPLE
                        {
                            let i_arity = RawWord::header_payload(i_hdr.0);
                            let inner_elems =
                                i_tail.get(1..1 + i_arity).ok_or(HeapErr::BadArg)?.to_vec();
                            stack.push(Step::MakeEscapedTuple(inner_elems.len()));
                            for &e in inner_elems.iter().rev() {
                                stack.push(Step::Visit(e));
                            }
                            continue;
                        }
                        // Zero-argument operator such as `{node}` or `{self}` has no children.
                        vals.push(w);
                        continue;
                    }
                    if let [first_el, _] = elems.as_slice()
                        && let Some(op_id) = first_el.as_atom()
                        && atoms.resolve(op_id).as_deref() == Some("const")
                    {
                        vals.push(w);
                        continue;
                    }
                    if let Some((&op_w, arg_elems)) = elems.split_first() {
                        stack.push(Step::MakeOpTuple(op_w, arg_elems.len()));
                        for &arg_w in arg_elems.iter().rev() {
                            stack.push(Step::Visit(arg_w));
                        }
                        continue;
                    }
                }
                if let Some(pairs) = dreamvm_core_heap::etf_wire::collect_map_pairs_iter(heap, w) {
                    if pairs.is_empty() {
                        vals.push(w);
                        continue;
                    }
                    stack.push(Step::MakeMap(pairs.len()));
                    for (k, v) in pairs.into_iter().rev() {
                        stack.push(Step::Visit(v));
                        stack.push(Step::Visit(k));
                    }
                    continue;
                }
                vals.push(w);
            }
            Step::MakeCons => {
                let t = vals.pop().ok_or(HeapErr::BadArg)?;
                let h = vals.pop().ok_or(HeapErr::BadArg)?;
                vals.push(heap.alloc_cons(h, t));
            }
            Step::MakeEscapedTuple(n) => {
                let base = vals.len().checked_sub(n).ok_or(HeapErr::BadArg)?;
                let slice = vals.get(base..).ok_or(HeapErr::BadArg)?;
                let inner = heap.alloc_tuple(slice);
                vals.truncate(base);
                vals.push(heap.alloc_tuple(&[inner]));
            }
            Step::MakeOpTuple(op_w, n) => {
                let base = vals.len().checked_sub(n).ok_or(HeapErr::BadArg)?;
                let slice = vals.get(base..).ok_or(HeapErr::BadArg)?;
                let mut tup_elems = Vec::with_capacity(1 + n);
                tup_elems.push(op_w);
                tup_elems.extend_from_slice(slice);
                vals.truncate(base);
                vals.push(heap.alloc_tuple(&tup_elems));
            }
            Step::MakeMap(n) => {
                let count = n.checked_mul(2).ok_or(HeapErr::BadArg)?;
                let base = vals.len().checked_sub(count).ok_or(HeapErr::BadArg)?;
                let mut pairs = Vec::with_capacity(n);
                let (chunks, _) = vals[base..].as_chunks::<2>();
                for &[k, v] in chunks {
                    pairs.push((k, v));
                }
                vals.truncate(base);
                let map_w = if n <= dreamvm_core_heap::flatmap::MAX_FLATMAP_ARITY {
                    dreamvm_core_heap::flatmap::alloc_flatmap_pairs_with_atoms_raw(
                        heap,
                        Some(atoms),
                        &pairs,
                    )?
                } else {
                    dreamvm_core_heap::hamt::alloc_hamt_from_pairs(heap, Some(atoms), &pairs)
                };
                vals.push(map_w);
            }
        }
    }

    vals.pop().ok_or(HeapErr::BadArg)
}

// ============================================================================
// Direct `CoreEtsBifEnv` & Entrypoints (`0` bounds-check panics, `0` sret)
// ============================================================================

/// Admits the BIF's atom table into the registry, refusing the call
/// (`badarg`) when it does not extend the registry's own.
macro_rules! sync_or_bad_arg {
    ($env:expr) => {
        if let Err(e) = $env.ets.sync_atoms($env.atoms) {
            return BifRet::err(BifErr::from_heap_err(e.into()));
        }
    };
}

/// Execution environment passed to direct [`CoreEtsBifFn`] entrypoints.
pub struct CoreEtsBifEnv<'ctx, 'call, 'vm> {
    /// Generational BIF heap context.
    pub ctx: &'ctx mut BifCtx<'call>,
    /// Calling process pid word.
    pub self_pid: RawWord,
    /// Shared VM atom table.
    pub atoms: &'vm AtomTable,
    /// Shared VM ETS registry.
    pub ets: &'vm CoreEtsRegistry,
    /// The VM's cold-handle table, home of compiled match specifications.
    pub cold: &'vm SharedColdResourceTable,
    /// Optional process-liveness oracle for `heir` and `give_away/3`.
    pub is_process_alive: Option<&'vm dyn Fn(RawWord) -> bool>,
    /// Optional `'ETS-TRANSFER'` delivery hook for `give_away/3`.
    pub on_transfer: Option<&'vm mut dyn FnMut(CoreEtsOwnerTransfer)>,
    /// Optional self-mailbox reply hook for `ets:internal_request_all/0`.
    /// Replies are enqueued only while this hook is set; without it the BIF
    /// still returns the correlation reference but sends nothing.
    pub on_self_message: Option<&'vm mut dyn FnMut(DetachedRow)>,
    /// Configured VM scheduler count for `ets:internal_request_all/0` (`0` defaults to `1`).
    pub scheduler_count: usize,
}

/// Zero-`dyn` static ETS BIF entrypoint returning single-register [`BifRet<'call>`] (`8 B` in `rax`).
pub type CoreEtsBifFn = for<'ctx, 'call, 'vm> fn(
    env: &mut CoreEtsBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call>;

/// Static entry in [`CORE_ETS_BIF_TABLE`].
#[derive(Clone, Copy)]
pub struct CoreEtsBifEntry {
    /// BEAM module (`"ets"`, or `"erts_internal"` for its ETS helpers).
    pub module: &'static str,
    /// BEAM function name.
    pub name: &'static str,
    /// BEAM arity.
    pub arity: u8,
    /// Direct BIF function pointer.
    pub func: CoreEtsBifFn,
}

/// Lookup and dispatch facade over [`CORE_ETS_BIF_TABLE`].
pub struct CoreEtsBifRegistry;

impl CoreEtsBifRegistry {
    /// Resolves `(module, name, arity)` to a slot index in [`CORE_ETS_BIF_TABLE`].
    #[inline]
    #[must_use]
    pub fn resolve_by_names(module: &str, name: &str, arity: u8) -> Option<usize> {
        CORE_ETS_BIF_TABLE
            .iter()
            .position(|e| e.arity == arity && e.module == module && e.name == name)
    }

    /// Resolves atomized `(mod_atom, fun_atom, arity)` to a slot index in [`CORE_ETS_BIF_TABLE`].
    #[must_use]
    pub fn resolve_atoms(
        atoms: &AtomTable,
        mod_atom: u32,
        fun_atom: u32,
        arity: u8,
    ) -> Option<usize> {
        atoms.with_read_slice(|slice| {
            let m = slice.get(mod_atom as usize)?.as_str();
            let f = slice.get(fun_atom as usize)?.as_str();
            Self::resolve_by_names(m, f, arity)
        })
    }

    /// Dispatches a previously resolved slot index against [`CoreEtsBifEnv`].
    #[inline(always)]
    pub fn call<'ctx, 'call, 'vm>(
        slot: usize,
        env: &mut CoreEtsBifEnv<'ctx, 'call, 'vm>,
        args: &[BifVal<'call>],
    ) -> BifRet<'call> {
        let Some(entry) = CORE_ETS_BIF_TABLE.get(slot) else {
            return BifRet::err(BifErr::BadArg);
        };
        (entry.func)(env, args)
    }
}

/// BIF entrypoint for `ets:new/2`.
pub fn ets_bif_new<'call>(
    env: &mut CoreEtsBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [name_arg, opts_arg] = args else {
        return BifRet::err(BifErr::BadArg);
    };
    let Some(name_atom) = name_arg.as_atom(BIF_RAW) else {
        return BifRet::err(BifErr::BadArg);
    };
    let opts = match parse_ets_new_options(&mut env.ctx.heap, env.atoms, opts_arg.raw(BIF_RAW)) {
        Ok(o) => o,
        Err(e) => return BifRet::err(BifErr::from_heap_err(e)),
    };
    match env.ets.create_table(
        &mut env.ctx.heap,
        env.atoms,
        env.self_pid,
        name_atom,
        opts,
        env.is_process_alive,
    ) {
        Ok((_, handle)) => BifRet::ok(BifVal::from_raw_unchecked_call(BIF_RAW, handle)),
        Err(e) => BifRet::err(BifErr::from_heap_err(e)),
    }
}

/// BIF entrypoint for `ets:insert/2`.
pub fn ets_bif_insert<'call>(
    env: &mut CoreEtsBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [tab_arg, obj_arg] = args else {
        return BifRet::err(BifErr::BadArg);
    };
    let Some(table) = resolve_table_with_cause(env.ets, &env.ctx.heap, tab_arg.raw(BIF_RAW)) else {
        return BifRet::err(BifErr::BadArg);
    };
    if table.table_type == TableType::OrderedSet {
        sync_or_bad_arg!(env);
    }
    match table.insert_in_heap(
        &mut env.ctx.heap,
        env.self_pid,
        tab_arg.raw(BIF_RAW).as_atom(),
        obj_arg.raw(BIF_RAW),
    ) {
        Ok(()) => BifRet::ok(BifVal::atom(BIF_RAW, ATOM_TRUE)),
        Err(e) => BifRet::err(BifErr::from_heap_err(e)),
    }
}

/// BIF entrypoint for `ets:insert_new/2`.
pub fn ets_bif_insert_new<'call>(
    env: &mut CoreEtsBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [tab_arg, obj_arg] = args else {
        return BifRet::err(BifErr::BadArg);
    };
    let Some(table) = resolve_table_with_cause(env.ets, &env.ctx.heap, tab_arg.raw(BIF_RAW)) else {
        return BifRet::err(BifErr::BadArg);
    };
    if table.table_type == TableType::OrderedSet {
        sync_or_bad_arg!(env);
    }
    match table.insert_new_in_heap(
        &mut env.ctx.heap,
        env.self_pid,
        tab_arg.raw(BIF_RAW).as_atom(),
        obj_arg.raw(BIF_RAW),
    ) {
        Ok(ok) => BifRet::ok(BifVal::atom(
            BIF_RAW,
            if ok { ATOM_TRUE } else { ATOM_FALSE },
        )),
        Err(e) => BifRet::err(BifErr::from_heap_err(e)),
    }
}

/// BIF entrypoint for `ets:lookup/2`.
pub fn ets_bif_lookup<'call>(
    env: &mut CoreEtsBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [tab_arg, key_arg] = args else {
        return BifRet::err(BifErr::BadArg);
    };
    let Some(table) = resolve_table_with_cause(env.ets, &env.ctx.heap, tab_arg.raw(BIF_RAW)) else {
        return BifRet::err(BifErr::BadArg);
    };
    if table.table_type == TableType::OrderedSet {
        sync_or_bad_arg!(env);
    }
    BifRet::from_heap_result(
        BIF_RAW,
        table.lookup_in_heap(
            &mut env.ctx.heap,
            env.self_pid,
            tab_arg.raw(BIF_RAW).as_atom(),
            key_arg.raw(BIF_RAW),
        ),
    )
}

/// BIF entrypoint for `ets:lookup_element/3`.
pub fn ets_bif_lookup_element_3<'call>(
    env: &mut CoreEtsBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [tab_arg, key_arg, pos_arg] = args else {
        return BifRet::err(BifErr::BadArg);
    };
    let Some(table) = resolve_table_with_cause(env.ets, &env.ctx.heap, tab_arg.raw(BIF_RAW)) else {
        return BifRet::err(BifErr::BadArg);
    };
    if !table.can_read(env.self_pid) {
        set_ets_cause("access");
        return BifRet::err(BifErr::BadArg);
    }
    let Some(pos_i64) = pos_arg.as_small().filter(|&p| p >= 1) else {
        return BifRet::err(BifErr::BadArg);
    };
    let pos = pos_i64 as usize;
    if let Some(imm) = table.lookup_immediate_element(
        env.self_pid,
        tab_arg.raw(BIF_RAW).as_atom(),
        key_arg.raw(BIF_RAW),
        pos,
    ) {
        return BifRet::ok(BifVal::from_raw_unchecked_call(BIF_RAW, imm));
    }
    if table.table_type == TableType::OrderedSet {
        sync_or_bad_arg!(env);
    }
    BifRet::from_heap_result(
        BIF_RAW,
        table.lookup_element_in_heap(
            &mut env.ctx.heap,
            env.self_pid,
            tab_arg.raw(BIF_RAW).as_atom(),
            key_arg.raw(BIF_RAW),
            pos,
        ),
    )
}

/// BIF entrypoint for `ets:lookup_element/4`.
pub fn ets_bif_lookup_element_4<'call>(
    env: &mut CoreEtsBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [tab_arg, key_arg, pos_arg, default_arg] = args else {
        return BifRet::err(BifErr::BadArg);
    };
    let Some(table) = resolve_table_with_cause(env.ets, &env.ctx.heap, tab_arg.raw(BIF_RAW)) else {
        return BifRet::err(BifErr::BadArg);
    };
    if !table.can_read(env.self_pid) {
        set_ets_cause("access");
        return BifRet::err(BifErr::BadArg);
    }
    let Some(pos_i64) = pos_arg.as_small().filter(|&p| p >= 1) else {
        return BifRet::err(BifErr::BadArg);
    };
    if table.table_type == TableType::OrderedSet {
        sync_or_bad_arg!(env);
    }
    BifRet::from_heap_result(
        BIF_RAW,
        table.lookup_element_default_in_heap(
            &mut env.ctx.heap,
            env.self_pid,
            tab_arg.raw(BIF_RAW).as_atom(),
            key_arg.raw(BIF_RAW),
            pos_i64 as usize,
            default_arg.raw(BIF_RAW),
        ),
    )
}

/// BIF entrypoint for `ets:member/2`.
pub fn ets_bif_member<'call>(
    env: &mut CoreEtsBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [tab_arg, key_arg] = args else {
        return BifRet::err(BifErr::BadArg);
    };
    let Some(table) = resolve_table_with_cause(env.ets, &env.ctx.heap, tab_arg.raw(BIF_RAW)) else {
        return BifRet::err(BifErr::BadArg);
    };
    if table.table_type == TableType::OrderedSet {
        sync_or_bad_arg!(env);
    }
    match table.member_in_heap(
        &env.ctx.heap,
        env.self_pid,
        tab_arg.raw(BIF_RAW).as_atom(),
        key_arg.raw(BIF_RAW),
    ) {
        Ok(present) => BifRet::ok(BifVal::atom(
            BIF_RAW,
            if present { ATOM_TRUE } else { ATOM_FALSE },
        )),
        Err(e) => BifRet::err(BifErr::from_heap_err(e)),
    }
}

/// BIF entrypoint for `ets:delete/1`.
pub fn ets_bif_delete_1<'call>(
    env: &mut CoreEtsBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [tab_arg] = args else {
        return BifRet::err(BifErr::BadArg);
    };
    match env
        .ets
        .delete_table(&env.ctx.heap, env.self_pid, tab_arg.raw(BIF_RAW))
    {
        Ok(()) => BifRet::ok(BifVal::atom(BIF_RAW, ATOM_TRUE)),
        Err(e) => BifRet::err(BifErr::from_heap_err(e)),
    }
}

/// BIF entrypoint for `ets:delete/2`.
pub fn ets_bif_delete_2<'call>(
    env: &mut CoreEtsBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [tab_arg, key_arg] = args else {
        return BifRet::err(BifErr::BadArg);
    };
    let Some(table) = resolve_table_with_cause(env.ets, &env.ctx.heap, tab_arg.raw(BIF_RAW)) else {
        return BifRet::err(BifErr::BadArg);
    };
    if table.table_type == TableType::OrderedSet {
        sync_or_bad_arg!(env);
    }
    match table.delete_key_in_heap(
        &env.ctx.heap,
        env.self_pid,
        tab_arg.raw(BIF_RAW).as_atom(),
        key_arg.raw(BIF_RAW),
    ) {
        Ok(()) => BifRet::ok(BifVal::atom(BIF_RAW, ATOM_TRUE)),
        Err(e) => BifRet::err(BifErr::from_heap_err(e)),
    }
}

/// BIF entrypoint for `ets:delete_object/2`.
pub fn ets_bif_delete_object<'call>(
    env: &mut CoreEtsBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [tab_arg, obj_arg] = args else {
        return BifRet::err(BifErr::BadArg);
    };
    let Some(table) = resolve_table_with_cause(env.ets, &env.ctx.heap, tab_arg.raw(BIF_RAW)) else {
        return BifRet::err(BifErr::BadArg);
    };
    if table.table_type == TableType::OrderedSet {
        sync_or_bad_arg!(env);
    }
    match table.delete_object_in_heap(
        &env.ctx.heap,
        env.self_pid,
        tab_arg.raw(BIF_RAW).as_atom(),
        obj_arg.raw(BIF_RAW),
    ) {
        Ok(()) => BifRet::ok(BifVal::atom(BIF_RAW, ATOM_TRUE)),
        Err(e) => BifRet::err(BifErr::from_heap_err(e)),
    }
}

/// BIF entrypoint for `ets:delete_all_objects/1`.
pub fn ets_bif_delete_all_objects<'call>(
    env: &mut CoreEtsBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [tab_arg] = args else {
        return BifRet::err(BifErr::BadArg);
    };
    let Some(table) = resolve_table_with_cause(env.ets, &env.ctx.heap, tab_arg.raw(BIF_RAW)) else {
        return BifRet::err(BifErr::BadArg);
    };
    match table.delete_all_objects(env.self_pid, tab_arg.raw(BIF_RAW).as_atom()) {
        Ok(()) => BifRet::ok(BifVal::atom(BIF_RAW, ATOM_TRUE)),
        Err(e) => BifRet::err(BifErr::from_heap_err(e)),
    }
}

/// BIF entrypoint for `ets:internal_delete_all/2`.
pub fn ets_bif_internal_delete_all<'call>(
    env: &mut CoreEtsBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [tab_arg, cont_arg] = args else {
        return BifRet::err(BifErr::BadArg);
    };
    let Some(table) = resolve_table_with_cause(env.ets, &env.ctx.heap, tab_arg.raw(BIF_RAW)) else {
        return BifRet::err(BifErr::BadArg);
    };
    if !table.can_write(env.self_pid) {
        set_ets_cause("access");
        return BifRet::err(BifErr::BadArg);
    }
    if cont_arg.raw(BIF_RAW) != RawWord::atom(ATOM_UNDEFINED) {
        return BifRet::ok(*cont_arg);
    }
    match table.delete_all_objects_counted(env.self_pid, tab_arg.raw(BIF_RAW).as_atom()) {
        Ok(n) => BifRet::ok(BifVal::from_raw_unchecked_call(
            BIF_RAW,
            from_u64(&mut env.ctx.heap, n as u64),
        )),
        Err(e) => BifRet::err(BifErr::from_heap_err(e)),
    }
}

/// BIF entrypoint for `ets:internal_select_delete/2`.
pub fn ets_bif_internal_select_delete<'call>(
    env: &mut CoreEtsBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    ets_bif_select_delete(env, args)
}

/// BIF entrypoint for `ets:internal_request_all/0`.
///
/// Returns a fresh correlation reference. When [`CoreEtsBifEnv::on_self_message`]
/// is set, the caller's mailbox receives `{Ref, AllHandles}` first and then one
/// empty `{Ref, []}` per additional configured scheduler, so a collector under
/// `Ref` observes one reply per scheduler. Without the hook no replies are
/// enqueued and only the reference is returned; hosts that wait on the
/// reference must supply the hook.
pub fn ets_bif_internal_request_all<'call>(
    env: &mut CoreEtsBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    if !args.is_empty() {
        return BifRet::err(BifErr::BadArg);
    }
    let ref_id = match env.ets.mint_request_ref_id() {
        Ok(id) => id,
        Err(e) => return BifRet::err(BifErr::from_heap_err(e)),
    };
    let req_ref = env.ctx.heap.alloc_local_ref(ref_id);
    if let Some(send_self) = &mut env.on_self_message {
        let scheds = env.scheduler_count.max(1);
        let all_list = env.ets.all_handles_in_heap(&mut env.ctx.heap);
        let first_msg = env.ctx.heap.alloc_tuple2(req_ref, all_list);
        match DetachedRow::from_heap_mut(&mut env.ctx.heap, first_msg) {
            Ok(d) => send_self(d),
            Err(e) => return BifRet::err(BifErr::from_heap_err(e)),
        }
        for _ in 1..scheds {
            let empty_msg = env.ctx.heap.alloc_tuple2(req_ref, RawWord::nil());
            match DetachedRow::from_heap_mut(&mut env.ctx.heap, empty_msg) {
                Ok(d) => send_self(d),
                Err(e) => return BifRet::err(BifErr::from_heap_err(e)),
            }
        }
    }
    BifRet::ok(BifVal::from_raw_unchecked_call(BIF_RAW, req_ref))
}

/// BIF entrypoint for `ets:match_spec_compile/1`.
pub fn ets_bif_match_spec_compile<'call>(
    env: &mut CoreEtsBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [ms_arg] = args else {
        return BifRet::err(BifErr::BadArg);
    };
    BifRet::from_heap_result(
        BIF_RAW,
        env.ets.compile_match_spec_in_heap(
            &mut env.ctx.heap,
            env.atoms,
            env.cold,
            ms_arg.raw(BIF_RAW),
        ),
    )
}

/// BIF entrypoint for `ets:is_compiled_ms/1`.
pub fn ets_bif_is_compiled_ms<'call>(
    env: &mut CoreEtsBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [term_arg] = args else {
        return BifRet::err(BifErr::BadArg);
    };
    let ok =
        CoreEtsRegistry::is_compiled_ms_in_heap(&env.ctx.heap, env.cold, term_arg.raw(BIF_RAW));
    BifRet::ok(BifVal::atom(
        BIF_RAW,
        if ok { ATOM_TRUE } else { ATOM_FALSE },
    ))
}

/// BIF entrypoint for `ets:match_spec_run_r/3`.
pub fn ets_bif_match_spec_run_r<'call>(
    env: &mut CoreEtsBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [list_arg, cms_arg, acc_arg] = args else {
        return BifRet::err(BifErr::BadArg);
    };
    BifRet::from_heap_result(
        BIF_RAW,
        env.ets.match_spec_run_r_in_heap(
            &mut env.ctx.heap,
            env.self_pid,
            env.atoms,
            env.cold,
            list_arg.raw(BIF_RAW),
            cms_arg.raw(BIF_RAW),
            acc_arg.raw(BIF_RAW),
        ),
    )
}

/// BIF entrypoint for `ets:take/2`.
pub fn ets_bif_take<'call>(
    env: &mut CoreEtsBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [tab_arg, key_arg] = args else {
        return BifRet::err(BifErr::BadArg);
    };
    let Some(table) = resolve_table_with_cause(env.ets, &env.ctx.heap, tab_arg.raw(BIF_RAW)) else {
        return BifRet::err(BifErr::BadArg);
    };
    if table.table_type == TableType::OrderedSet {
        sync_or_bad_arg!(env);
    }
    BifRet::from_heap_result(
        BIF_RAW,
        table.take_in_heap(
            &mut env.ctx.heap,
            env.self_pid,
            tab_arg.raw(BIF_RAW).as_atom(),
            key_arg.raw(BIF_RAW),
        ),
    )
}

/// BIF entrypoint for `ets:update_counter/3`.
pub fn ets_bif_update_counter_3<'call>(
    env: &mut CoreEtsBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [tab_arg, key_arg, op_arg] = args else {
        return BifRet::err(BifErr::BadArg);
    };
    let Some(table) = resolve_table_with_cause(env.ets, &env.ctx.heap, tab_arg.raw(BIF_RAW)) else {
        return BifRet::err(BifErr::BadArg);
    };
    if table.table_type == TableType::OrderedSet {
        sync_or_bad_arg!(env);
    }
    BifRet::from_heap_result(
        BIF_RAW,
        table.update_counter_in_heap(
            &mut env.ctx.heap,
            env.self_pid,
            tab_arg.raw(BIF_RAW).as_atom(),
            key_arg.raw(BIF_RAW),
            op_arg.raw(BIF_RAW),
            None,
        ),
    )
}

/// BIF entrypoint for `ets:update_counter/4`.
pub fn ets_bif_update_counter_4<'call>(
    env: &mut CoreEtsBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [tab_arg, key_arg, op_arg, def_arg] = args else {
        return BifRet::err(BifErr::BadArg);
    };
    let Some(table) = resolve_table_with_cause(env.ets, &env.ctx.heap, tab_arg.raw(BIF_RAW)) else {
        return BifRet::err(BifErr::BadArg);
    };
    if table.table_type == TableType::OrderedSet {
        sync_or_bad_arg!(env);
    }
    BifRet::from_heap_result(
        BIF_RAW,
        table.update_counter_in_heap(
            &mut env.ctx.heap,
            env.self_pid,
            tab_arg.raw(BIF_RAW).as_atom(),
            key_arg.raw(BIF_RAW),
            op_arg.raw(BIF_RAW),
            Some(def_arg.raw(BIF_RAW)),
        ),
    )
}

/// BIF entrypoint for `ets:update_element/3`.
pub fn ets_bif_update_element_3<'call>(
    env: &mut CoreEtsBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [tab_arg, key_arg, spec_arg] = args else {
        return BifRet::err(BifErr::BadArg);
    };
    let Some(table) = resolve_table_with_cause(env.ets, &env.ctx.heap, tab_arg.raw(BIF_RAW)) else {
        return BifRet::err(BifErr::BadArg);
    };
    if table.table_type == TableType::OrderedSet {
        sync_or_bad_arg!(env);
    }
    match table.update_element_in_heap(
        &mut env.ctx.heap,
        env.self_pid,
        tab_arg.raw(BIF_RAW).as_atom(),
        key_arg.raw(BIF_RAW),
        spec_arg.raw(BIF_RAW),
        None,
    ) {
        Ok(found) => BifRet::ok(BifVal::atom(
            BIF_RAW,
            if found { ATOM_TRUE } else { ATOM_FALSE },
        )),
        Err(e) => BifRet::err(BifErr::from_heap_err(e)),
    }
}

/// BIF entrypoint for `ets:update_element/4`.
pub fn ets_bif_update_element_4<'call>(
    env: &mut CoreEtsBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [tab_arg, key_arg, spec_arg, def_arg] = args else {
        return BifRet::err(BifErr::BadArg);
    };
    let Some(table) = resolve_table_with_cause(env.ets, &env.ctx.heap, tab_arg.raw(BIF_RAW)) else {
        return BifRet::err(BifErr::BadArg);
    };
    if table.table_type == TableType::OrderedSet {
        sync_or_bad_arg!(env);
    }
    match table.update_element_in_heap(
        &mut env.ctx.heap,
        env.self_pid,
        tab_arg.raw(BIF_RAW).as_atom(),
        key_arg.raw(BIF_RAW),
        spec_arg.raw(BIF_RAW),
        Some(def_arg.raw(BIF_RAW)),
    ) {
        Ok(found) => BifRet::ok(BifVal::atom(
            BIF_RAW,
            if found { ATOM_TRUE } else { ATOM_FALSE },
        )),
        Err(e) => BifRet::err(BifErr::from_heap_err(e)),
    }
}

/// The BIF outcome of a select page: its result, an error, or the scan handed
/// back to the scheduler after billing the rounds already run.
fn select_page_bif_ret<'call>(
    ctx: &mut BifCtx<'call>,
    page: Result<SelectPage, HeapErr>,
) -> BifRet<'call> {
    match page {
        Ok(page) => page.into_bif_ret(ctx),
        Err(e) => BifRet::err(BifErr::from_heap_err(e)),
    }
}

/// BIF entrypoint for `ets:select/1`.
pub fn ets_bif_select_1<'call>(
    env: &mut CoreEtsBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [cont_arg] = args else {
        return BifRet::err(BifErr::BadArg);
    };
    let page = env.ets.select_continue_page(
        &mut env.ctx.heap,
        env.atoms,
        env.cold,
        env.self_pid,
        cont_arg.raw(BIF_RAW),
    );
    select_page_bif_ret(env.ctx, page)
}

/// BIF entrypoint for `ets:select/2`.
pub fn ets_bif_select_2<'call>(
    env: &mut CoreEtsBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [tab_arg, ms_arg] = args else {
        return BifRet::err(BifErr::BadArg);
    };
    let Some(table) = resolve_table_with_cause(env.ets, &env.ctx.heap, tab_arg.raw(BIF_RAW)) else {
        return BifRet::err(BifErr::BadArg);
    };
    sync_or_bad_arg!(env);
    // An empty match specification matches nothing (`analyze_pattern` with no heads).
    if ms_arg.raw(BIF_RAW).is_nil() && table.can_read(env.self_pid) {
        return BifRet::ok(BifVal::from_raw_unchecked_call(BIF_RAW, RawWord::nil()));
    }
    BifRet::from_heap_result(
        BIF_RAW,
        table.select_in_heap(
            &mut env.ctx.heap,
            env.atoms,
            env.self_pid,
            tab_arg.raw(BIF_RAW).as_atom(),
            ms_arg.raw(BIF_RAW),
        ),
    )
}

/// BIF entrypoint for `ets:select/3`.
pub fn ets_bif_select_3<'call>(
    env: &mut CoreEtsBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [tab_arg, ms_arg, limit_arg] = args else {
        return BifRet::err(BifErr::BadArg);
    };
    let Some(table) = resolve_table_with_cause(env.ets, &env.ctx.heap, tab_arg.raw(BIF_RAW)) else {
        return BifRet::err(BifErr::BadArg);
    };
    if !table.can_read(env.self_pid) {
        set_ets_cause("access");
        return BifRet::err(BifErr::BadArg);
    }
    let Some(limit_i64) = limit_arg.as_small().filter(|&l| l >= 1) else {
        return BifRet::err(BifErr::BadArg);
    };
    sync_or_bad_arg!(env);
    if ms_arg.raw(BIF_RAW).is_nil() {
        return BifRet::ok(BifVal::from_raw_unchecked_call(
            BIF_RAW,
            end_of_table_word(env.atoms),
        ));
    }
    let ms = match CompiledMatchSpec::compile_from_heap(
        &mut env.ctx.heap,
        env.atoms,
        ms_arg.raw(BIF_RAW),
    ) {
        Ok(m) => Arc::new(m),
        Err(e) => return BifRet::err(BifErr::from_heap_err(e)),
    };
    let heads = ms_heads(&env.ctx.heap, ms_arg.raw(BIF_RAW));
    let page = env.ets.select_chunk_page(
        &mut env.ctx.heap,
        env.atoms,
        env.cold,
        env.self_pid,
        tab_arg.raw(BIF_RAW),
        ms,
        &heads,
        limit_i64 as usize,
        false,
    );
    select_page_bif_ret(env.ctx, page)
}

/// BIF entrypoint for `ets:select_count/2`.
pub fn ets_bif_select_count<'call>(
    env: &mut CoreEtsBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [tab_arg, ms_arg] = args else {
        return BifRet::err(BifErr::BadArg);
    };
    let Some(table) = resolve_table_with_cause(env.ets, &env.ctx.heap, tab_arg.raw(BIF_RAW)) else {
        return BifRet::err(BifErr::BadArg);
    };
    sync_or_bad_arg!(env);
    // An empty match specification matches nothing (`analyze_pattern` with no heads).
    if ms_arg.raw(BIF_RAW).is_nil() && table.can_read(env.self_pid) {
        return BifRet::ok(BifVal::from_raw_unchecked_call(BIF_RAW, RawWord::small(0)));
    }
    match table.select_count_in_heap(
        &mut env.ctx.heap,
        env.atoms,
        env.self_pid,
        tab_arg.raw(BIF_RAW).as_atom(),
        ms_arg.raw(BIF_RAW),
    ) {
        Ok(n) => BifRet::ok(BifVal::from_raw_unchecked_call(
            BIF_RAW,
            from_u64(&mut env.ctx.heap, n as u64),
        )),
        Err(e) => BifRet::err(BifErr::from_heap_err(e)),
    }
}

/// BIF entrypoint for `ets:select_delete/2`.
pub fn ets_bif_select_delete<'call>(
    env: &mut CoreEtsBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [tab_arg, ms_arg] = args else {
        return BifRet::err(BifErr::BadArg);
    };
    let Some(table) = resolve_table_with_cause(env.ets, &env.ctx.heap, tab_arg.raw(BIF_RAW)) else {
        return BifRet::err(BifErr::BadArg);
    };
    sync_or_bad_arg!(env);
    // An empty match specification matches nothing (`analyze_pattern` with no heads).
    if ms_arg.raw(BIF_RAW).is_nil() && table.can_write(env.self_pid) {
        return BifRet::ok(BifVal::from_raw_unchecked_call(BIF_RAW, RawWord::small(0)));
    }
    match table.select_delete_in_heap(
        &mut env.ctx.heap,
        env.atoms,
        env.self_pid,
        tab_arg.raw(BIF_RAW).as_atom(),
        ms_arg.raw(BIF_RAW),
    ) {
        Ok(n) => BifRet::ok(BifVal::from_raw_unchecked_call(
            BIF_RAW,
            from_u64(&mut env.ctx.heap, n as u64),
        )),
        Err(e) => BifRet::err(BifErr::from_heap_err(e)),
    }
}

/// BIF entrypoint for `ets:select_replace/2`.
pub fn ets_bif_select_replace<'call>(
    env: &mut CoreEtsBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [tab_arg, ms_arg] = args else {
        return BifRet::err(BifErr::BadArg);
    };
    let Some(table) = resolve_table_with_cause(env.ets, &env.ctx.heap, tab_arg.raw(BIF_RAW)) else {
        return BifRet::err(BifErr::BadArg);
    };
    sync_or_bad_arg!(env);
    match table.select_replace_in_heap(
        &mut env.ctx.heap,
        env.atoms,
        env.self_pid,
        tab_arg.raw(BIF_RAW).as_atom(),
        ms_arg.raw(BIF_RAW),
    ) {
        Ok(n) => BifRet::ok(BifVal::from_raw_unchecked_call(
            BIF_RAW,
            from_u64(&mut env.ctx.heap, n as u64),
        )),
        Err(e) => BifRet::err(BifErr::from_heap_err(e)),
    }
}

/// BIF entrypoint for `ets:select_reverse/1`.
pub fn ets_bif_select_reverse_1<'call>(
    env: &mut CoreEtsBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    ets_bif_select_1(env, args)
}

/// BIF entrypoint for `ets:select_reverse/2`.
pub fn ets_bif_select_reverse_2<'call>(
    env: &mut CoreEtsBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [tab_arg, ms_arg] = args else {
        return BifRet::err(BifErr::BadArg);
    };
    let Some(table) = resolve_table_with_cause(env.ets, &env.ctx.heap, tab_arg.raw(BIF_RAW)) else {
        return BifRet::err(BifErr::BadArg);
    };
    sync_or_bad_arg!(env);
    // An empty match specification matches nothing (`analyze_pattern` with no heads).
    if ms_arg.raw(BIF_RAW).is_nil() && table.can_read(env.self_pid) {
        return BifRet::ok(BifVal::from_raw_unchecked_call(BIF_RAW, RawWord::nil()));
    }
    BifRet::from_heap_result(
        BIF_RAW,
        table.select_reverse_in_heap(
            &mut env.ctx.heap,
            env.atoms,
            env.self_pid,
            tab_arg.raw(BIF_RAW).as_atom(),
            ms_arg.raw(BIF_RAW),
        ),
    )
}

/// BIF entrypoint for `ets:select_reverse/3`.
pub fn ets_bif_select_reverse_3<'call>(
    env: &mut CoreEtsBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [tab_arg, ms_arg, limit_arg] = args else {
        return BifRet::err(BifErr::BadArg);
    };
    let Some(table) = resolve_table_with_cause(env.ets, &env.ctx.heap, tab_arg.raw(BIF_RAW)) else {
        return BifRet::err(BifErr::BadArg);
    };
    if !table.can_read(env.self_pid) {
        set_ets_cause("access");
        return BifRet::err(BifErr::BadArg);
    }
    let Some(limit_i64) = limit_arg.as_small().filter(|&l| l >= 1) else {
        return BifRet::err(BifErr::BadArg);
    };
    sync_or_bad_arg!(env);
    if ms_arg.raw(BIF_RAW).is_nil() {
        return BifRet::ok(BifVal::from_raw_unchecked_call(
            BIF_RAW,
            end_of_table_word(env.atoms),
        ));
    }
    let ms = match CompiledMatchSpec::compile_from_heap(
        &mut env.ctx.heap,
        env.atoms,
        ms_arg.raw(BIF_RAW),
    ) {
        Ok(m) => Arc::new(m),
        Err(e) => return BifRet::err(BifErr::from_heap_err(e)),
    };
    let heads = ms_heads(&env.ctx.heap, ms_arg.raw(BIF_RAW));
    let page = env.ets.select_chunk_page(
        &mut env.ctx.heap,
        env.atoms,
        env.cold,
        env.self_pid,
        tab_arg.raw(BIF_RAW),
        ms,
        &heads,
        limit_i64 as usize,
        true,
    );
    select_page_bif_ret(env.ctx, page)
}

/// BIF entrypoint for `ets:match/1`.
pub fn ets_bif_match_1<'call>(
    env: &mut CoreEtsBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    ets_bif_select_1(env, args)
}

/// BIF entrypoint for `ets:match/2`.
pub fn ets_bif_match_2<'call>(
    env: &mut CoreEtsBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [tab_arg, pat_arg] = args else {
        return BifRet::err(BifErr::BadArg);
    };
    let Some(table) = resolve_table_with_cause(env.ets, &env.ctx.heap, tab_arg.raw(BIF_RAW)) else {
        return BifRet::err(BifErr::BadArg);
    };
    sync_or_bad_arg!(env);
    BifRet::from_heap_result(
        BIF_RAW,
        table.match_in_heap(
            &mut env.ctx.heap,
            env.atoms,
            env.self_pid,
            tab_arg.raw(BIF_RAW).as_atom(),
            pat_arg.raw(BIF_RAW),
        ),
    )
}

/// BIF entrypoint for `ets:match/3`.
pub fn ets_bif_match_3<'call>(
    env: &mut CoreEtsBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [tab_arg, pat_arg, limit_arg] = args else {
        return BifRet::err(BifErr::BadArg);
    };
    let Some(table) = resolve_table_with_cause(env.ets, &env.ctx.heap, tab_arg.raw(BIF_RAW)) else {
        return BifRet::err(BifErr::BadArg);
    };
    if !table.can_read(env.self_pid) {
        set_ets_cause("access");
        return BifRet::err(BifErr::BadArg);
    }
    let Some(limit_i64) = limit_arg.as_small().filter(|&l| l >= 1) else {
        return BifRet::err(BifErr::BadArg);
    };
    sync_or_bad_arg!(env);
    let ms = match compile_pattern_ms(&mut env.ctx.heap, env.atoms, pat_arg.raw(BIF_RAW), "$$") {
        Ok(m) => Arc::new(m),
        Err(e) => return BifRet::err(BifErr::from_heap_err(e)),
    };
    let heads = [pat_arg.raw(BIF_RAW)];
    let page = env.ets.select_chunk_page(
        &mut env.ctx.heap,
        env.atoms,
        env.cold,
        env.self_pid,
        tab_arg.raw(BIF_RAW),
        ms,
        &heads,
        limit_i64 as usize,
        false,
    );
    select_page_bif_ret(env.ctx, page)
}

/// BIF entrypoint for `ets:match_object/1`.
pub fn ets_bif_match_object_1<'call>(
    env: &mut CoreEtsBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    ets_bif_select_1(env, args)
}

/// BIF entrypoint for `ets:match_object/2`.
pub fn ets_bif_match_object_2<'call>(
    env: &mut CoreEtsBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [tab_arg, pat_arg] = args else {
        return BifRet::err(BifErr::BadArg);
    };
    let Some(table) = resolve_table_with_cause(env.ets, &env.ctx.heap, tab_arg.raw(BIF_RAW)) else {
        return BifRet::err(BifErr::BadArg);
    };
    sync_or_bad_arg!(env);
    BifRet::from_heap_result(
        BIF_RAW,
        table.match_object_in_heap(
            &mut env.ctx.heap,
            env.atoms,
            env.self_pid,
            tab_arg.raw(BIF_RAW).as_atom(),
            pat_arg.raw(BIF_RAW),
        ),
    )
}

/// BIF entrypoint for `ets:match_object/3`.
pub fn ets_bif_match_object_3<'call>(
    env: &mut CoreEtsBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [tab_arg, pat_arg, limit_arg] = args else {
        return BifRet::err(BifErr::BadArg);
    };
    let Some(table) = resolve_table_with_cause(env.ets, &env.ctx.heap, tab_arg.raw(BIF_RAW)) else {
        return BifRet::err(BifErr::BadArg);
    };
    if !table.can_read(env.self_pid) {
        set_ets_cause("access");
        return BifRet::err(BifErr::BadArg);
    }
    let Some(limit_i64) = limit_arg.as_small().filter(|&l| l >= 1) else {
        return BifRet::err(BifErr::BadArg);
    };
    sync_or_bad_arg!(env);
    let ms = match CompiledMatchSpec::compile_match_object_from_heap(
        &mut env.ctx.heap,
        env.atoms,
        pat_arg.raw(BIF_RAW),
    ) {
        Ok(m) => Arc::new(m),
        Err(e) => return BifRet::err(BifErr::from_heap_err(e)),
    };
    let heads = [pat_arg.raw(BIF_RAW)];
    let page = env.ets.select_chunk_page(
        &mut env.ctx.heap,
        env.atoms,
        env.cold,
        env.self_pid,
        tab_arg.raw(BIF_RAW),
        ms,
        &heads,
        limit_i64 as usize,
        false,
    );
    select_page_bif_ret(env.ctx, page)
}

/// BIF entrypoint for `ets:match_delete/2`.
pub fn ets_bif_match_delete<'call>(
    env: &mut CoreEtsBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [tab_arg, pat_arg] = args else {
        return BifRet::err(BifErr::BadArg);
    };
    let Some(table) = resolve_table_with_cause(env.ets, &env.ctx.heap, tab_arg.raw(BIF_RAW)) else {
        return BifRet::err(BifErr::BadArg);
    };
    sync_or_bad_arg!(env);
    match table.match_delete_in_heap(
        &mut env.ctx.heap,
        env.atoms,
        env.self_pid,
        tab_arg.raw(BIF_RAW).as_atom(),
        pat_arg.raw(BIF_RAW),
    ) {
        Ok(()) => BifRet::ok(BifVal::atom(BIF_RAW, ATOM_TRUE)),
        Err(e) => BifRet::err(BifErr::from_heap_err(e)),
    }
}

/// BIF entrypoint for `ets:first/1`.
pub fn ets_bif_first<'call>(
    env: &mut CoreEtsBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [tab_arg] = args else {
        return BifRet::err(BifErr::BadArg);
    };
    let Some(table) = resolve_table_with_cause(env.ets, &env.ctx.heap, tab_arg.raw(BIF_RAW)) else {
        return BifRet::err(BifErr::BadArg);
    };
    BifRet::from_heap_result(
        BIF_RAW,
        table.first_in_heap(
            &mut env.ctx.heap,
            env.atoms,
            env.self_pid,
            tab_arg.raw(BIF_RAW).as_atom(),
        ),
    )
}

/// BIF entrypoint for `erts_internal:ets_lookup_binary_info/2`: the binaries
/// of the objects under `Key`, for `ets:info(Tab, binary)` (`erl_db.c`).
pub fn ets_bif_lookup_binary_info<'call>(
    env: &mut CoreEtsBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [tab_arg, key_arg] = args else {
        return BifRet::err(BifErr::BadArg);
    };
    let Some(table) = resolve_table_with_cause(env.ets, &env.ctx.heap, tab_arg.raw(BIF_RAW)) else {
        return BifRet::err(BifErr::BadArg);
    };
    if !table.can_read(env.self_pid) {
        set_ets_cause("access");
        return BifRet::err(BifErr::BadArg);
    }
    if table.table_type == TableType::OrderedSet {
        sync_or_bad_arg!(env);
    }
    let infos = {
        let _lock = match table.mutation_read_via(tab_arg.raw(BIF_RAW).as_atom()) {
            Ok(lock) => lock,
            Err(e) => return BifRet::err(BifErr::from_heap_err(e)),
        };
        table
            .table
            .binary_infos_for_key(&env.ctx.heap, key_arg.raw(BIF_RAW))
    };
    let list = binary_info_list(&mut env.ctx.heap, infos);
    BifRet::ok(BifVal::from_raw_unchecked_call(BIF_RAW, list))
}

/// BIF entrypoint for `erts_internal:ets_super_user/1` (`erl_db.c`).
pub fn ets_bif_super_user<'call>(
    env: &mut CoreEtsBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let on = match args {
        [flag] if flag.raw(BIF_RAW) == RawWord::atom(ATOM_TRUE) => true,
        [flag] if flag.raw(BIF_RAW) == RawWord::atom(ATOM_FALSE) => false,
        _ => return BifRet::err(BifErr::BadArg),
    };
    env.ets.set_super_user(env.self_pid, on);
    BifRet::ok(BifVal::atom(BIF_RAW, ATOM_OK))
}

/// BIF entrypoint for `ets:last/1`.
pub fn ets_bif_last<'call>(
    env: &mut CoreEtsBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [tab_arg] = args else {
        return BifRet::err(BifErr::BadArg);
    };
    let Some(table) = resolve_table_with_cause(env.ets, &env.ctx.heap, tab_arg.raw(BIF_RAW)) else {
        return BifRet::err(BifErr::BadArg);
    };
    BifRet::from_heap_result(
        BIF_RAW,
        table.last_in_heap(
            &mut env.ctx.heap,
            env.atoms,
            env.self_pid,
            tab_arg.raw(BIF_RAW).as_atom(),
        ),
    )
}

/// BIF entrypoint for `ets:next/2`.
pub fn ets_bif_next<'call>(
    env: &mut CoreEtsBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [tab_arg, key_arg] = args else {
        return BifRet::err(BifErr::BadArg);
    };
    let Some(table) = resolve_table_with_cause(env.ets, &env.ctx.heap, tab_arg.raw(BIF_RAW)) else {
        return BifRet::err(BifErr::BadArg);
    };
    if table.table_type == TableType::OrderedSet {
        sync_or_bad_arg!(env);
    }
    BifRet::from_heap_result(
        BIF_RAW,
        table.next_in_heap(
            &mut env.ctx.heap,
            env.atoms,
            env.self_pid,
            tab_arg.raw(BIF_RAW).as_atom(),
            key_arg.raw(BIF_RAW),
        ),
    )
}

/// BIF entrypoint for `ets:prev/2`.
pub fn ets_bif_prev<'call>(
    env: &mut CoreEtsBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [tab_arg, key_arg] = args else {
        return BifRet::err(BifErr::BadArg);
    };
    let Some(table) = resolve_table_with_cause(env.ets, &env.ctx.heap, tab_arg.raw(BIF_RAW)) else {
        return BifRet::err(BifErr::BadArg);
    };
    if table.table_type == TableType::OrderedSet {
        sync_or_bad_arg!(env);
    }
    BifRet::from_heap_result(
        BIF_RAW,
        table.prev_in_heap(
            &mut env.ctx.heap,
            env.atoms,
            env.self_pid,
            tab_arg.raw(BIF_RAW).as_atom(),
            key_arg.raw(BIF_RAW),
        ),
    )
}

/// BIF entrypoint for `ets:first_lookup/1`.
pub fn ets_bif_first_lookup<'call>(
    env: &mut CoreEtsBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [tab_arg] = args else {
        return BifRet::err(BifErr::BadArg);
    };
    let Some(table) = resolve_table_with_cause(env.ets, &env.ctx.heap, tab_arg.raw(BIF_RAW)) else {
        return BifRet::err(BifErr::BadArg);
    };
    BifRet::from_heap_result(
        BIF_RAW,
        table.first_lookup_in_heap(
            &mut env.ctx.heap,
            env.atoms,
            env.self_pid,
            tab_arg.raw(BIF_RAW).as_atom(),
        ),
    )
}

/// BIF entrypoint for `ets:last_lookup/1`.
pub fn ets_bif_last_lookup<'call>(
    env: &mut CoreEtsBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [tab_arg] = args else {
        return BifRet::err(BifErr::BadArg);
    };
    let Some(table) = resolve_table_with_cause(env.ets, &env.ctx.heap, tab_arg.raw(BIF_RAW)) else {
        return BifRet::err(BifErr::BadArg);
    };
    BifRet::from_heap_result(
        BIF_RAW,
        table.last_lookup_in_heap(
            &mut env.ctx.heap,
            env.atoms,
            env.self_pid,
            tab_arg.raw(BIF_RAW).as_atom(),
        ),
    )
}

/// BIF entrypoint for `ets:next_lookup/2`.
pub fn ets_bif_next_lookup<'call>(
    env: &mut CoreEtsBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [tab_arg, key_arg] = args else {
        return BifRet::err(BifErr::BadArg);
    };
    let Some(table) = resolve_table_with_cause(env.ets, &env.ctx.heap, tab_arg.raw(BIF_RAW)) else {
        return BifRet::err(BifErr::BadArg);
    };
    if table.table_type == TableType::OrderedSet {
        sync_or_bad_arg!(env);
    }
    BifRet::from_heap_result(
        BIF_RAW,
        table.next_lookup_in_heap(
            &mut env.ctx.heap,
            env.atoms,
            env.self_pid,
            tab_arg.raw(BIF_RAW).as_atom(),
            key_arg.raw(BIF_RAW),
        ),
    )
}

/// BIF entrypoint for `ets:prev_lookup/2`.
pub fn ets_bif_prev_lookup<'call>(
    env: &mut CoreEtsBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [tab_arg, key_arg] = args else {
        return BifRet::err(BifErr::BadArg);
    };
    let Some(table) = resolve_table_with_cause(env.ets, &env.ctx.heap, tab_arg.raw(BIF_RAW)) else {
        return BifRet::err(BifErr::BadArg);
    };
    if table.table_type == TableType::OrderedSet {
        sync_or_bad_arg!(env);
    }
    BifRet::from_heap_result(
        BIF_RAW,
        table.prev_lookup_in_heap(
            &mut env.ctx.heap,
            env.atoms,
            env.self_pid,
            tab_arg.raw(BIF_RAW).as_atom(),
            key_arg.raw(BIF_RAW),
        ),
    )
}

/// BIF entrypoint for `ets:slot/2`.
pub fn ets_bif_slot<'call>(
    env: &mut CoreEtsBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [tab_arg, pos_arg] = args else {
        return BifRet::err(BifErr::BadArg);
    };
    let Some(table) = resolve_table_with_cause(env.ets, &env.ctx.heap, tab_arg.raw(BIF_RAW)) else {
        return BifRet::err(BifErr::BadArg);
    };
    if !table.can_read(env.self_pid) {
        set_ets_cause("access");
        return BifRet::err(BifErr::BadArg);
    }
    let Some(pos_i64) = pos_arg.as_small().filter(|&p| p >= 0) else {
        return BifRet::err(BifErr::BadArg);
    };
    BifRet::from_heap_result(
        BIF_RAW,
        table.slot_in_heap(
            &mut env.ctx.heap,
            env.atoms,
            env.self_pid,
            tab_arg.raw(BIF_RAW).as_atom(),
            pos_i64 as usize,
        ),
    )
}

/// BIF entrypoint for `ets:info/1`.
pub fn ets_bif_info_1<'call>(
    env: &mut CoreEtsBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [tab_arg] = args else {
        return BifRet::err(BifErr::BadArg);
    };
    let tab = tab_arg.raw(BIF_RAW);
    if !is_ets_tab_handle(&env.ctx.heap, tab) {
        set_ets_cause("type");
        return BifRet::err(BifErr::BadArg);
    }
    let Some(table) = env.ets.resolve_table(&env.ctx.heap, tab) else {
        return BifRet::ok(BifVal::atom(BIF_RAW, ATOM_UNDEFINED));
    };
    let seq_before = table.rename_seq.load(AtomicOrdering::Acquire);
    let res = table.info_all_in_heap(&mut env.ctx.heap, env.atoms);
    if !table.name_is_current(tab.as_atom())
        || (tab.as_atom().is_some() && table.rename_seq.load(AtomicOrdering::Acquire) != seq_before)
    {
        return BifRet::ok(BifVal::atom(BIF_RAW, ATOM_UNDEFINED));
    }
    BifRet::ok(BifVal::from_raw_unchecked_call(BIF_RAW, res))
}

/// BIF entrypoint for `ets:info/2`.
pub fn ets_bif_info_2<'call>(
    env: &mut CoreEtsBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [tab_arg, item_arg] = args else {
        return BifRet::err(BifErr::BadArg);
    };
    let tab = tab_arg.raw(BIF_RAW);
    if !is_ets_tab_handle(&env.ctx.heap, tab) {
        set_ets_cause("type");
        return BifRet::err(BifErr::BadArg);
    }
    let Some(table) = env.ets.resolve_table(&env.ctx.heap, tab) else {
        return BifRet::ok(BifVal::atom(BIF_RAW, ATOM_UNDEFINED));
    };
    let Some(item_atom) = item_arg.as_atom(BIF_RAW) else {
        return BifRet::err(BifErr::BadArg);
    };
    let Some(item_name) = env.atoms.resolve(item_atom) else {
        return BifRet::err(BifErr::BadArg);
    };
    let seq_before = table.rename_seq.load(AtomicOrdering::Acquire);
    let item = table.info_item_in_heap(&mut env.ctx.heap, env.atoms, &item_name);
    if !table.name_is_current(tab.as_atom())
        || (tab.as_atom().is_some() && table.rename_seq.load(AtomicOrdering::Acquire) != seq_before)
    {
        return BifRet::ok(BifVal::atom(BIF_RAW, ATOM_UNDEFINED));
    }
    match item {
        Some(w) => BifRet::ok(BifVal::from_raw_unchecked_call(BIF_RAW, w)),
        None => BifRet::err(BifErr::BadArg),
    }
}

/// BIF entrypoint for `ets:safe_fixtable/2`.
pub fn ets_bif_safe_fixtable<'call>(
    env: &mut CoreEtsBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [tab_arg, flag_arg] = args else {
        return BifRet::err(BifErr::BadArg);
    };
    let Some(table) = resolve_table_with_cause(env.ets, &env.ctx.heap, tab_arg.raw(BIF_RAW)) else {
        return BifRet::err(BifErr::BadArg);
    };
    if !table.can_read(env.self_pid) {
        set_ets_cause("access");
        return BifRet::err(BifErr::BadArg);
    }
    let Ok(fix) = parse_bool_atom(flag_arg.raw(BIF_RAW)) else {
        return BifRet::err(BifErr::BadArg);
    };
    // Fixation is table-level state; the name only has to still address this table.
    let _lock = match table.mutation_read_via(tab_arg.raw(BIF_RAW).as_atom()) {
        Ok(lock) => lock,
        Err(e) => return BifRet::err(BifErr::from_heap_err(e)),
    };
    table.safe_fixtable(env.self_pid, fix);
    BifRet::ok(BifVal::atom(BIF_RAW, ATOM_TRUE))
}

/// BIF entrypoint for `ets:give_away/3`.
pub fn ets_bif_give_away<'call>(
    env: &mut CoreEtsBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [tab_arg, pid_arg, gift_arg] = args else {
        return BifRet::err(BifErr::BadArg);
    };
    match env.ets.give_away_in_heap(
        &mut env.ctx.heap,
        env.self_pid,
        tab_arg.raw(BIF_RAW),
        pid_arg.raw(BIF_RAW),
        gift_arg.raw(BIF_RAW),
        env.is_process_alive,
    ) {
        Ok(transfer) => {
            if let Some(cb) = &mut env.on_transfer {
                cb(transfer);
            }
            BifRet::ok(BifVal::atom(BIF_RAW, ATOM_TRUE))
        }
        Err(e) => BifRet::err(BifErr::from_heap_err(e)),
    }
}

/// BIF entrypoint for `ets:rename/2`.
pub fn ets_bif_rename<'call>(
    env: &mut CoreEtsBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [tab_arg, name_arg] = args else {
        return BifRet::err(BifErr::BadArg);
    };
    let Some(table) = resolve_table_with_cause(env.ets, &env.ctx.heap, tab_arg.raw(BIF_RAW)) else {
        return BifRet::err(BifErr::BadArg);
    };
    if !table.can_write(env.self_pid) {
        set_ets_cause("access");
        return BifRet::err(BifErr::BadArg);
    }
    let Some(new_name_atom) = name_arg.as_atom(BIF_RAW) else {
        return BifRet::err(BifErr::BadArg);
    };
    BifRet::from_heap_result(
        BIF_RAW,
        env.ets.rename_table(
            &mut env.ctx.heap,
            env.self_pid,
            tab_arg.raw(BIF_RAW),
            new_name_atom,
        ),
    )
}

/// BIF entrypoint for `ets:setopts/2`.
pub fn ets_bif_setopts<'call>(
    env: &mut CoreEtsBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [tab_arg, opts_arg] = args else {
        return BifRet::err(BifErr::BadArg);
    };
    match env.ets.setopts_in_heap(
        &mut env.ctx.heap,
        env.atoms,
        env.self_pid,
        tab_arg.raw(BIF_RAW),
        opts_arg.raw(BIF_RAW),
        env.is_process_alive,
    ) {
        Ok(()) => BifRet::ok(BifVal::atom(BIF_RAW, ATOM_TRUE)),
        Err(e) => BifRet::err(BifErr::from_heap_err(e)),
    }
}

/// BIF entrypoint for `ets:tab2list/1`.
pub fn ets_bif_tab2list<'call>(
    env: &mut CoreEtsBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [tab_arg] = args else {
        return BifRet::err(BifErr::BadArg);
    };
    let Some(table) = resolve_table_with_cause(env.ets, &env.ctx.heap, tab_arg.raw(BIF_RAW)) else {
        return BifRet::err(BifErr::BadArg);
    };
    BifRet::from_heap_result(
        BIF_RAW,
        table.tab2list_in_heap(
            &mut env.ctx.heap,
            env.self_pid,
            tab_arg.raw(BIF_RAW).as_atom(),
        ),
    )
}

/// BIF entrypoint for `ets:whereis/1`.
pub fn ets_bif_whereis<'call>(
    env: &mut CoreEtsBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [name_arg] = args else {
        return BifRet::err(BifErr::BadArg);
    };
    let Some(name_atom) = name_arg.as_atom(BIF_RAW) else {
        return BifRet::err(BifErr::BadArg);
    };
    match env.ets.whereis_ref_id(name_atom) {
        Some(ref_id) => {
            let tid_ref = env.ctx.heap.alloc_local_ref(ref_id);
            BifRet::ok(BifVal::from_raw_unchecked_call(BIF_RAW, tid_ref))
        }
        None => BifRet::ok(BifVal::atom(BIF_RAW, ATOM_UNDEFINED)),
    }
}

/// BIF entrypoint for `ets:all/0`.
pub fn ets_bif_all<'call>(
    env: &mut CoreEtsBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    if !args.is_empty() {
        return BifRet::err(BifErr::BadArg);
    }
    let list = env.ets.all_handles_in_heap(&mut env.ctx.heap);
    BifRet::ok(BifVal::from_raw_unchecked_call(BIF_RAW, list))
}

// ============================================================================
// Unified Direct & `#[bif]` / `CoreBifFn` Compat Dispatch Tables
// ============================================================================

struct LazyCoreEtsEntry {
    key: u64,
    epoch: u64,
    weak: Weak<CoreEtsRegistry>,
}

struct FastTableSlot {
    active_ptr: usize,
    reg_id: u64,
    bound_epoch: u64,
    is_named: bool,
    tab_key: u64,
    weak: Option<Weak<CoreEtsTable>>,
}

impl FastTableSlot {
    const fn const_empty() -> Self {
        Self {
            active_ptr: 0,
            reg_id: 0,
            bound_epoch: 0,
            is_named: false,
            tab_key: 0,
            weak: None,
        }
    }
}

struct FastEtsTls {
    slots: [FastTableSlot; 4],
    next_evict: usize,
}

impl FastEtsTls {
    const fn const_new() -> Self {
        Self {
            slots: [const { FastTableSlot::const_empty() }; 4],
            next_evict: 0,
        }
    }
}

static ACTIVE_CORE_ETS_DEPTH: AtomicUsize = AtomicUsize::new(0);

thread_local! {
    static ACTIVE_CORE_ETS: RefCell<Option<Arc<CoreEtsRegistry>>> = const { RefCell::new(None) };
    static LAZY_CORE_ETS: RefCell<Option<LazyCoreEtsEntry>> = const { RefCell::new(None) };
    static FAST_ETS_TLS: RefCell<FastEtsTls> = const { RefCell::new(FastEtsTls::const_new()) };
}

type BoundCoreEtsEntry = (u64, Weak<CoreEtsRegistry>);

static BOUND_CORE_ETS: LazyLock<RwLock<HashMap<u64, BoundCoreEtsEntry>>> =
    LazyLock::new(|| RwLock::new(HashMap::new()));

/// Monotonic generation bumped on every `bind_core_ets_registry` / `CoreEtsBindingGuard::drop`
/// so thread-local `LAZY_CORE_ETS` and `FAST_ETS_TLS` caches invalidate immediately without holding strong `Arc`s.
static BOUND_ETS_EPOCH: AtomicU64 = AtomicU64::new(1);

/// Monotonic binding identifier sealing [`CoreEtsBindingGuard::drop`] to its own installation.
static NEXT_BINDING_ID: AtomicU64 = AtomicU64::new(1);

/// Runs `f` with `registry` installed as the thread-local active [`CoreEtsRegistry`]
/// for `CoreBifFn` / `#[bif]` calls.
pub fn with_active_core_ets_registry<R>(
    registry: &Arc<CoreEtsRegistry>,
    f: impl FnOnce() -> R,
) -> R {
    ACTIVE_CORE_ETS_DEPTH.fetch_add(1, AtomicOrdering::Release);
    ACTIVE_CORE_ETS.with(|cell| {
        let prev = cell.borrow_mut().replace(Arc::clone(registry));
        let _guard = CoreEtsTlsRestore { prev };
        f()
    })
}

struct CoreEtsTlsRestore {
    prev: Option<Arc<CoreEtsRegistry>>,
}

impl Drop for CoreEtsTlsRestore {
    fn drop(&mut self) {
        ACTIVE_CORE_ETS.with(|cell| {
            *cell.borrow_mut() = self.prev.take();
        });
        ACTIVE_CORE_ETS_DEPTH.fetch_sub(1, AtomicOrdering::Release);
    }
}

/// RAII guard binding a [`CoreEtsRegistry`] to a `dreamvm_core_heap::ets::EtsRegistry`
/// instance so [`CoreBifEnv`] calls dispatch directly onto `CoreEtsRegistry`.
pub struct CoreEtsBindingGuard {
    key: u64,
    binding_id: u64,
    _keep: Arc<CoreEtsRegistry>,
}

static FALLBACK_CORE_ETS: LazyLock<RwLock<HashMap<u64, Arc<CoreEtsRegistry>>>> =
    LazyLock::new(|| RwLock::new(HashMap::new()));

impl Drop for CoreEtsBindingGuard {
    fn drop(&mut self) {
        let removed = {
            let mut bound = BOUND_CORE_ETS
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if bound
                .get(&self.key)
                .is_some_and(|(id, _)| *id == self.binding_id)
            {
                bound.remove(&self.key);
                true
            } else {
                false
            }
        };
        if removed {
            FALLBACK_CORE_ETS
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .remove(&self.key);
            BOUND_ETS_EPOCH.fetch_add(1, AtomicOrdering::Release);
        }
    }
}

/// Binds `core_ets` to `heap_ets` for the lifetime of the returned [`CoreEtsBindingGuard`].
#[must_use]
pub fn bind_core_ets_registry(
    heap_ets: &dreamvm_core_heap::ets::EtsRegistry,
    core_ets: Arc<CoreEtsRegistry>,
) -> CoreEtsBindingGuard {
    register_heap_hooks();
    let key = heap_ets.instance_id();
    let binding_id = NEXT_BINDING_ID.fetch_add(1, AtomicOrdering::Relaxed);
    BOUND_CORE_ETS
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .insert(key, (binding_id, Arc::downgrade(&core_ets)));
    BOUND_ETS_EPOCH.fetch_add(1, AtomicOrdering::Release);
    CoreEtsBindingGuard {
        key,
        binding_id,
        _keep: core_ets,
    }
}

#[inline]
fn resolve_core_ets_for_env(
    heap_ets: &dreamvm_core_heap::ets::EtsRegistry,
) -> Arc<CoreEtsRegistry> {
    if ACTIVE_CORE_ETS_DEPTH.load(AtomicOrdering::Acquire) != 0
        && let Some(arc) = ACTIVE_CORE_ETS.with(|cell| cell.borrow().clone())
    {
        return arc;
    }
    let key = heap_ets.instance_id();
    let epoch = BOUND_ETS_EPOCH.load(AtomicOrdering::Acquire);
    if let Some(arc) = LAZY_CORE_ETS.with(|cell| {
        let borrow = cell.borrow();
        let entry = borrow.as_ref()?;
        if entry.key == key && entry.epoch == epoch {
            entry.weak.upgrade()
        } else {
            None
        }
    }) {
        return arc;
    }
    resolve_core_ets_for_env_slow(key)
}

/// Registers the heap registry's drop and table-count callbacks once.
fn register_heap_hooks() {
    static REGISTER: std::sync::Once = std::sync::Once::new();
    REGISTER.call_once(|| {
        dreamvm_core_heap::ets::register_ets_registry_drop_hook(evict_fallback_core_ets_on_drop);
        dreamvm_core_heap::ets::register_ets_table_count_hook(core_ets_table_count);
    });
}

/// The table count of the registry that re-hosts heap registry `key`, if any.
fn core_ets_table_count(key: u64) -> Option<usize> {
    let bound = BOUND_CORE_ETS
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get(&key)
        .and_then(|(_, weak)| weak.upgrade());
    let registry = bound.or_else(|| {
        FALLBACK_CORE_ETS
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&key)
            .cloned()
    })?;
    Some(registry.table_count())
}

fn evict_fallback_core_ets_on_drop(key: u64) {
    BOUND_CORE_ETS
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .remove(&key);
    if FALLBACK_CORE_ETS
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .remove(&key)
        .is_some()
    {
        BOUND_ETS_EPOCH.fetch_add(1, AtomicOrdering::Release);
    }
}

#[cold]
#[inline(never)]
fn resolve_core_ets_for_env_slow(key: u64) -> Arc<CoreEtsRegistry> {
    register_heap_hooks();
    let epoch = BOUND_ETS_EPOCH.load(AtomicOrdering::Acquire);
    let arc = if let Some(arc) = BOUND_CORE_ETS
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get(&key)
        .and_then(|(_, weak)| weak.upgrade())
    {
        arc
    } else if let Some(arc) = FALLBACK_CORE_ETS
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get(&key)
        .cloned()
    {
        arc
    } else {
        let mut guard = FALLBACK_CORE_ETS
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        Arc::clone(
            guard
                .entry(key)
                .or_insert_with(|| Arc::new(CoreEtsRegistry::new())),
        )
    };
    let weak = Arc::downgrade(&arc);
    LAZY_CORE_ETS.with(|cell| {
        *cell.borrow_mut() = Some(LazyCoreEtsEntry { key, epoch, weak });
    });
    arc
}

/// Resolves `tab_word` through the 4-slot thread-local `Weak<CoreEtsTable>` cache.
/// Eligible cache hits need no global `CoreEtsRegistry` `RwLock`, no `SipHash`, and no
/// `OriginAlloc<Ets>` retention; a miss resolves through [`resolve_fast_table_miss`].
#[inline(always)]
fn resolve_fast_table(
    env: &CoreBifEnv<'_, '_, '_>,
    tab_word: RawWord,
) -> Option<Arc<CoreEtsTable>> {
    let (is_named, tab_key) = if let Some(atom_id) = tab_word.as_atom() {
        (true, u64::from(atom_id))
    } else {
        let ref_id = read_local_ref_id(&env.ctx.heap, tab_word)?;
        if (ref_id & ETS_REF_KIND_MASK) != ETS_TID_REF_FLAG {
            return None;
        }
        (false, ref_id & ETS_REF_ID_MASK)
    };
    let (active_ptr, reg_id, bound_epoch) =
        if ACTIVE_CORE_ETS_DEPTH.load(AtomicOrdering::Relaxed) != 0 {
            let ptr = ACTIVE_CORE_ETS.with(|cell| {
                cell.borrow()
                    .as_ref()
                    .map_or(0usize, |arc| Arc::as_ptr(arc) as usize)
            });
            if ptr != 0 {
                (ptr, 0, 0)
            } else {
                (
                    0,
                    env.meta.ets.instance_id(),
                    BOUND_ETS_EPOCH.load(AtomicOrdering::Acquire),
                )
            }
        } else {
            (
                0,
                env.meta.ets.instance_id(),
                BOUND_ETS_EPOCH.load(AtomicOrdering::Acquire),
            )
        };
    if let Some(table) = FAST_ETS_TLS.with(|cell| {
        let borrow = cell.borrow();
        for slot in &borrow.slots {
            if slot.tab_key == tab_key
                && slot.is_named == is_named
                && slot.active_ptr == active_ptr
                && slot.reg_id == reg_id
                && slot.bound_epoch == bound_epoch
                && let Some(weak) = &slot.weak
                && let Some(t) = weak.upgrade()
                && t.alive_in_registry.load(AtomicOrdering::Acquire)
                && (!is_named
                    || t.registered_name_atom.load(AtomicOrdering::Acquire) == tab_key as u32)
            {
                return Some(t);
            }
        }
        None
    }) {
        if table.table_type != TableType::OrderedSet
            || table.atoms_ptr == core::ptr::from_ref(env.meta.atoms) as usize
        {
            return Some(table);
        }
        return None;
    }
    resolve_fast_table_miss(
        env,
        active_ptr,
        reg_id,
        bound_epoch,
        is_named,
        tab_key,
        tab_word,
    )
}

#[cold]
#[inline(never)]
fn resolve_fast_table_miss(
    env: &CoreBifEnv<'_, '_, '_>,
    active_ptr: usize,
    reg_id: u64,
    bound_epoch: u64,
    is_named: bool,
    tab_key: u64,
    tab_word: RawWord,
) -> Option<Arc<CoreEtsTable>> {
    let core_ets = resolve_core_ets_for_env(env.meta.ets);
    let table = core_ets.resolve_table(&env.ctx.heap, tab_word)?;
    if table.table_type == TableType::OrderedSet {
        // A mismatched atom table is refused (`badarg`) on the checked path.
        core_ets.sync_atoms(env.meta.atoms).ok()?;
    }
    let weak = Some(Arc::downgrade(&table));
    FAST_ETS_TLS.with(|cell| {
        let mut borrow = cell.borrow_mut();
        let idx = borrow.next_evict & 3;
        borrow.next_evict = borrow.next_evict.wrapping_add(1);
        borrow.slots[idx] = FastTableSlot {
            active_ptr,
            reg_id,
            bound_epoch,
            is_named,
            tab_key,
            weak,
        };
    });
    if table.table_type != TableType::OrderedSet
        || table.atoms_ptr == core::ptr::from_ref(env.meta.atoms) as usize
    {
        Some(table)
    } else {
        None
    }
}

#[inline]
fn try_fast_ets_compat<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
    name: &'static str,
    arity: u8,
) -> Option<BifRet<'call>> {
    match (name.as_bytes(), arity) {
        (b"lookup", 2) => {
            let [tab_arg, key_arg] = args else {
                return None;
            };
            let table = resolve_fast_table(env, tab_arg.raw(BIF_RAW))?;
            let via_name = tab_arg.raw(BIF_RAW).as_atom();
            Some(BifRet::from_heap_result(
                BIF_RAW,
                table.lookup_in_heap(
                    &mut env.ctx.heap,
                    env.meta.self_pid,
                    via_name,
                    key_arg.raw(BIF_RAW),
                ),
            ))
        }
        (b"insert", 2) => {
            let [tab_arg, obj_arg] = args else {
                return None;
            };
            let table = resolve_fast_table(env, tab_arg.raw(BIF_RAW))?;
            let via_name = tab_arg.raw(BIF_RAW).as_atom();
            Some(
                match table.insert_in_heap(
                    &mut env.ctx.heap,
                    env.meta.self_pid,
                    via_name,
                    obj_arg.raw(BIF_RAW),
                ) {
                    Ok(()) => BifRet::ok(BifVal::atom(BIF_RAW, ATOM_TRUE)),
                    Err(e) => BifRet::err(BifErr::from_heap_err(e)),
                },
            )
        }
        (b"lookup_element", 3) => {
            let [tab_arg, key_arg, pos_arg] = args else {
                return None;
            };
            let table = resolve_fast_table(env, tab_arg.raw(BIF_RAW))?;
            let via_name = tab_arg.raw(BIF_RAW).as_atom();
            if !table.can_read(env.meta.self_pid) {
                set_ets_cause("access");
                return Some(BifRet::err(BifErr::BadArg));
            }
            let Some(pos_i64) = pos_arg.as_small().filter(|&p| p >= 1) else {
                return Some(BifRet::err(BifErr::BadArg));
            };
            let pos = pos_i64 as usize;
            if let Some(imm) = table.lookup_immediate_element(
                env.meta.self_pid,
                via_name,
                key_arg.raw(BIF_RAW),
                pos,
            ) {
                return Some(BifRet::ok(BifVal::from_raw_unchecked_call(BIF_RAW, imm)));
            }
            Some(BifRet::from_heap_result(
                BIF_RAW,
                table.lookup_element_in_heap(
                    &mut env.ctx.heap,
                    env.meta.self_pid,
                    via_name,
                    key_arg.raw(BIF_RAW),
                    pos,
                ),
            ))
        }
        (b"lookup_element", 4) => {
            let [tab_arg, key_arg, pos_arg, def_arg] = args else {
                return None;
            };
            let table = resolve_fast_table(env, tab_arg.raw(BIF_RAW))?;
            let via_name = tab_arg.raw(BIF_RAW).as_atom();
            if !table.can_read(env.meta.self_pid) {
                set_ets_cause("access");
                return Some(BifRet::err(BifErr::BadArg));
            }
            let Some(pos_i64) = pos_arg.as_small().filter(|&p| p >= 1) else {
                return Some(BifRet::err(BifErr::BadArg));
            };
            Some(BifRet::from_heap_result(
                BIF_RAW,
                table.lookup_element_default_in_heap(
                    &mut env.ctx.heap,
                    env.meta.self_pid,
                    via_name,
                    key_arg.raw(BIF_RAW),
                    pos_i64 as usize,
                    def_arg.raw(BIF_RAW),
                ),
            ))
        }
        (b"update_counter", 3) => {
            let [tab_arg, key_arg, op_arg] = args else {
                return None;
            };
            let table = resolve_fast_table(env, tab_arg.raw(BIF_RAW))?;
            let via_name = tab_arg.raw(BIF_RAW).as_atom();
            Some(BifRet::from_heap_result(
                BIF_RAW,
                table.update_counter_in_heap(
                    &mut env.ctx.heap,
                    env.meta.self_pid,
                    via_name,
                    key_arg.raw(BIF_RAW),
                    op_arg.raw(BIF_RAW),
                    None,
                ),
            ))
        }
        (b"member", 2) => {
            let [tab_arg, key_arg] = args else {
                return None;
            };
            let table = resolve_fast_table(env, tab_arg.raw(BIF_RAW))?;
            let via_name = tab_arg.raw(BIF_RAW).as_atom();
            Some(
                match table.member_in_heap(
                    &env.ctx.heap,
                    env.meta.self_pid,
                    via_name,
                    key_arg.raw(BIF_RAW),
                ) {
                    Ok(present) => BifRet::ok(BifVal::atom(
                        BIF_RAW,
                        if present { ATOM_TRUE } else { ATOM_FALSE },
                    )),
                    Err(e) => BifRet::err(BifErr::from_heap_err(e)),
                },
            )
        }
        _ => None,
    }
}

/// Returns `true` only for lifecycle/control ETS BIFs that consult `host_hooks`
/// (`new` with heir liveness, `give_away`, `setopts`, `internal_request_all`).
const fn bif_needs_host_hooks(name: &str) -> bool {
    matches!(
        name.as_bytes(),
        b"new" | b"give_away" | b"setopts" | b"internal_request_all"
    )
}

#[inline]
fn dispatch_via_core_bif_env<'call, const NEEDS_HOOKS: bool>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
    f: CoreEtsBifFn,
) -> BifRet<'call> {
    if NEEDS_HOOKS {
        return dispatch_via_core_bif_env_with_hooks(env, args, f);
    }
    let core_ets = resolve_core_ets_for_env(env.meta.ets);
    let mut ets_env = CoreEtsBifEnv {
        ctx: env.ctx,
        self_pid: env.meta.self_pid,
        atoms: env.meta.atoms,
        ets: &core_ets,
        cold: env.meta.resources,
        is_process_alive: None,
        on_transfer: None,
        on_self_message: None,
        scheduler_count: 1,
    };
    f(&mut ets_env, args)
}

#[cold]
#[inline(never)]
fn dispatch_via_core_bif_env_with_hooks<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
    f: CoreEtsBifFn,
) -> BifRet<'call> {
    let core_ets = resolve_core_ets_for_env(env.meta.ets);
    let hooks = core_ets
        .host_hooks
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    let self_pid = env.meta.self_pid;
    let mut transfer_cb = |tr: CoreEtsOwnerTransfer| {
        if let Some(sink) = &hooks.on_transfer {
            sink(tr);
        }
    };
    let mut self_msg_cb = |row: DetachedRow| {
        if let Some(sink) = &hooks.on_self_message {
            sink(self_pid, row);
        }
    };
    let alive_cb = |pid: RawWord| hooks.is_alive.as_ref().is_none_or(|f| f(pid));
    let mut ets_env = CoreEtsBifEnv {
        ctx: env.ctx,
        self_pid,
        atoms: env.meta.atoms,
        ets: &core_ets,
        cold: env.meta.resources,
        is_process_alive: hooks
            .is_alive
            .as_ref()
            .map(|_| &alive_cb as &dyn Fn(RawWord) -> bool),
        on_transfer: hooks.on_transfer.as_ref().map(|_| &mut transfer_cb as _),
        on_self_message: hooks
            .on_self_message
            .as_ref()
            .map(|_| &mut self_msg_cb as _),
        scheduler_count: hooks.scheduler_count.max(1),
    };
    f(&mut ets_env, args)
}

/// `[{Id, Size, Refc}]` for binary descriptors, in order (`erts_bld_bin_list`).
fn binary_info_list(heap: &mut HeapMut<'_>, infos: Vec<(u64, usize, usize)>) -> RawWord {
    let mut list = RawWord::nil();
    for (addr, sz, rc) in infos.into_iter().rev() {
        let addr_w = from_u64(heap, addr);
        let sz_w = from_u64(heap, sz as u64);
        let rc_w = from_u64(heap, rc as u64);
        let tup = heap.alloc_tuple(&[addr_w, sz_w, rc_w]);
        list = heap.alloc_cons(tup, list);
    }
    list
}

/// Retains `dreamvm-ets`'s `CoreBifRegistration` inventory slice across static linking.
#[doc(hidden)]
#[must_use]
pub const fn core_bif_link_anchor() -> usize {
    CORE_ETS_COMPAT_BIF_TABLE.len()
}

macro_rules! declare_core_ets_bifs {
    ($(($module:tt, $bif_name:tt, $arity:tt, $direct_fn:ident, $compat_fn:ident, $shim_fn:ident)),* $(,)?) => {
        /// Complete direct `ets:*` / `erts_internal:*` BIF table. The `#[bif]`
        /// compatibility wrappers below dispatch onto these entries through
        /// [`CoreEtsBifEnv`]; [`CoreEtsBifRegistry`] resolves and calls them directly.
        pub static CORE_ETS_BIF_TABLE: &[CoreEtsBifEntry] = &[
            $(
                CoreEtsBifEntry {
                    module: $module,
                    name: $bif_name,
                    arity: $arity,
                    func: $direct_fn,
                },
            )*
        ];

        $(
            #[dreamvm_bif_macro::bif(raw, module = $module, name = $bif_name, arity = $arity)]
            fn $compat_fn<'ctx, 'call, 'vm>(
                env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
                args: &[BifVal<'call>],
            ) -> BifRet<'call> {
                // `try_fast_ets_compat` declines every operation it does not
                // implement; its match is the single fast-route operation list.
                if let Some(ret) = try_fast_ets_compat(env, args, $bif_name, $arity) {
                    return ret;
                }
                dispatch_via_core_bif_env::<{ bif_needs_host_hooks($bif_name) }>(
                    env,
                    args,
                    $direct_fn,
                )
            }
        )*

        /// Static `CoreBifEntry` table exposing all `ets:*` BIFs via [`CoreBifEnv`].
        pub static CORE_ETS_COMPAT_BIF_TABLE: &[CoreBifEntry] = &[
            $(
                CoreBifEntry {
                    module: $module,
                    name: $bif_name,
                    arity: $arity,
                    func: $shim_fn,
                },
            )*
        ];
    };
}

declare_core_ets_bifs! {
    ("ets", "new", 2, ets_bif_new, cbif_rehost_ets_new_2, cbif_rehost_ets_new_2_shim),
    ("ets", "insert", 2, ets_bif_insert, cbif_rehost_ets_insert_2, cbif_rehost_ets_insert_2_shim),
    ("ets", "insert_new", 2, ets_bif_insert_new, cbif_rehost_ets_insert_new_2, cbif_rehost_ets_insert_new_2_shim),
    ("ets", "lookup", 2, ets_bif_lookup, cbif_rehost_ets_lookup_2, cbif_rehost_ets_lookup_2_shim),
    ("ets", "lookup_element", 3, ets_bif_lookup_element_3, cbif_rehost_ets_lookup_element_3, cbif_rehost_ets_lookup_element_3_shim),
    ("ets", "lookup_element", 4, ets_bif_lookup_element_4, cbif_rehost_ets_lookup_element_4, cbif_rehost_ets_lookup_element_4_shim),
    ("ets", "member", 2, ets_bif_member, cbif_rehost_ets_member_2, cbif_rehost_ets_member_2_shim),
    ("ets", "delete", 1, ets_bif_delete_1, cbif_rehost_ets_delete_1, cbif_rehost_ets_delete_1_shim),
    ("ets", "delete", 2, ets_bif_delete_2, cbif_rehost_ets_delete_2, cbif_rehost_ets_delete_2_shim),
    ("ets", "delete_object", 2, ets_bif_delete_object, cbif_rehost_ets_delete_object_2, cbif_rehost_ets_delete_object_2_shim),
    ("ets", "delete_all_objects", 1, ets_bif_delete_all_objects, cbif_rehost_ets_delete_all_objects_1, cbif_rehost_ets_delete_all_objects_1_shim),
    ("ets", "internal_delete_all", 2, ets_bif_internal_delete_all, cbif_rehost_ets_internal_delete_all_2, cbif_rehost_ets_internal_delete_all_2_shim),
    ("ets", "internal_select_delete", 2, ets_bif_internal_select_delete, cbif_rehost_ets_internal_select_delete_2, cbif_rehost_ets_internal_select_delete_2_shim),
    ("ets", "internal_request_all", 0, ets_bif_internal_request_all, cbif_rehost_ets_internal_request_all_0, cbif_rehost_ets_internal_request_all_0_shim),
    ("ets", "match_spec_compile", 1, ets_bif_match_spec_compile, cbif_rehost_ets_match_spec_compile_1, cbif_rehost_ets_match_spec_compile_1_shim),
    ("ets", "is_compiled_ms", 1, ets_bif_is_compiled_ms, cbif_rehost_ets_is_compiled_ms_1, cbif_rehost_ets_is_compiled_ms_1_shim),
    ("ets", "match_spec_run_r", 3, ets_bif_match_spec_run_r, cbif_rehost_ets_match_spec_run_r_3, cbif_rehost_ets_match_spec_run_r_3_shim),
    ("ets", "take", 2, ets_bif_take, cbif_rehost_ets_take_2, cbif_rehost_ets_take_2_shim),
    ("ets", "update_counter", 3, ets_bif_update_counter_3, cbif_rehost_ets_update_counter_3, cbif_rehost_ets_update_counter_3_shim),
    ("ets", "update_counter", 4, ets_bif_update_counter_4, cbif_rehost_ets_update_counter_4, cbif_rehost_ets_update_counter_4_shim),
    ("ets", "update_element", 3, ets_bif_update_element_3, cbif_rehost_ets_update_element_3, cbif_rehost_ets_update_element_3_shim),
    ("ets", "update_element", 4, ets_bif_update_element_4, cbif_rehost_ets_update_element_4, cbif_rehost_ets_update_element_4_shim),
    ("ets", "select", 1, ets_bif_select_1, cbif_rehost_ets_select_1, cbif_rehost_ets_select_1_shim),
    ("ets", "select", 2, ets_bif_select_2, cbif_rehost_ets_select_2, cbif_rehost_ets_select_2_shim),
    ("ets", "select", 3, ets_bif_select_3, cbif_rehost_ets_select_3, cbif_rehost_ets_select_3_shim),
    ("ets", "select_count", 2, ets_bif_select_count, cbif_rehost_ets_select_count_2, cbif_rehost_ets_select_count_2_shim),
    ("ets", "select_delete", 2, ets_bif_select_delete, cbif_rehost_ets_select_delete_2, cbif_rehost_ets_select_delete_2_shim),
    ("ets", "select_replace", 2, ets_bif_select_replace, cbif_rehost_ets_select_replace_2, cbif_rehost_ets_select_replace_2_shim),
    ("ets", "select_reverse", 1, ets_bif_select_reverse_1, cbif_rehost_ets_select_reverse_1, cbif_rehost_ets_select_reverse_1_shim),
    ("ets", "select_reverse", 2, ets_bif_select_reverse_2, cbif_rehost_ets_select_reverse_2, cbif_rehost_ets_select_reverse_2_shim),
    ("ets", "select_reverse", 3, ets_bif_select_reverse_3, cbif_rehost_ets_select_reverse_3, cbif_rehost_ets_select_reverse_3_shim),
    ("ets", "match", 1, ets_bif_match_1, cbif_rehost_ets_match_1, cbif_rehost_ets_match_1_shim),
    ("ets", "match", 2, ets_bif_match_2, cbif_rehost_ets_match_2, cbif_rehost_ets_match_2_shim),
    ("ets", "match", 3, ets_bif_match_3, cbif_rehost_ets_match_3, cbif_rehost_ets_match_3_shim),
    ("ets", "match_object", 1, ets_bif_match_object_1, cbif_rehost_ets_match_object_1, cbif_rehost_ets_match_object_1_shim),
    ("ets", "match_object", 2, ets_bif_match_object_2, cbif_rehost_ets_match_object_2, cbif_rehost_ets_match_object_2_shim),
    ("ets", "match_object", 3, ets_bif_match_object_3, cbif_rehost_ets_match_object_3, cbif_rehost_ets_match_object_3_shim),
    ("ets", "match_delete", 2, ets_bif_match_delete, cbif_rehost_ets_match_delete_2, cbif_rehost_ets_match_delete_2_shim),
    ("ets", "first", 1, ets_bif_first, cbif_rehost_ets_first_1, cbif_rehost_ets_first_1_shim),
    // `erts_internal:ets_raw_first/1` and `ets_raw_next/2` (`erl_db.c`):
    // currently delegate to `ets_bif_first`/`ets_bif_next` because `ets_full`
    // hash tombstones do not retain pseudo-deleted key identities under fixation.
    ("erts_internal", "ets_raw_first", 1, ets_bif_first, cbif_rehost_erts_internal_ets_raw_first_1, cbif_rehost_erts_internal_ets_raw_first_1_shim),
    ("erts_internal", "ets_raw_next", 2, ets_bif_next, cbif_rehost_erts_internal_ets_raw_next_2, cbif_rehost_erts_internal_ets_raw_next_2_shim),
    ("erts_internal", "ets_lookup_binary_info", 2, ets_bif_lookup_binary_info, cbif_rehost_erts_internal_ets_lookup_binary_info_2, cbif_rehost_erts_internal_ets_lookup_binary_info_2_shim),
    ("erts_internal", "ets_super_user", 1, ets_bif_super_user, cbif_rehost_erts_internal_ets_super_user_1, cbif_rehost_erts_internal_ets_super_user_1_shim),
    ("ets", "last", 1, ets_bif_last, cbif_rehost_ets_last_1, cbif_rehost_ets_last_1_shim),
    ("ets", "next", 2, ets_bif_next, cbif_rehost_ets_next_2, cbif_rehost_ets_next_2_shim),
    ("ets", "prev", 2, ets_bif_prev, cbif_rehost_ets_prev_2, cbif_rehost_ets_prev_2_shim),
    ("ets", "first_lookup", 1, ets_bif_first_lookup, cbif_rehost_ets_first_lookup_1, cbif_rehost_ets_first_lookup_1_shim),
    ("ets", "last_lookup", 1, ets_bif_last_lookup, cbif_rehost_ets_last_lookup_1, cbif_rehost_ets_last_lookup_1_shim),
    ("ets", "next_lookup", 2, ets_bif_next_lookup, cbif_rehost_ets_next_lookup_2, cbif_rehost_ets_next_lookup_2_shim),
    ("ets", "prev_lookup", 2, ets_bif_prev_lookup, cbif_rehost_ets_prev_lookup_2, cbif_rehost_ets_prev_lookup_2_shim),
    ("ets", "slot", 2, ets_bif_slot, cbif_rehost_ets_slot_2, cbif_rehost_ets_slot_2_shim),
    ("ets", "info", 1, ets_bif_info_1, cbif_rehost_ets_info_1, cbif_rehost_ets_info_1_shim),
    ("ets", "info", 2, ets_bif_info_2, cbif_rehost_ets_info_2, cbif_rehost_ets_info_2_shim),
    ("ets", "safe_fixtable", 2, ets_bif_safe_fixtable, cbif_rehost_ets_safe_fixtable_2, cbif_rehost_ets_safe_fixtable_2_shim),
    ("ets", "give_away", 3, ets_bif_give_away, cbif_rehost_ets_give_away_3, cbif_rehost_ets_give_away_3_shim),
    ("ets", "rename", 2, ets_bif_rename, cbif_rehost_ets_rename_2, cbif_rehost_ets_rename_2_shim),
    ("ets", "setopts", 2, ets_bif_setopts, cbif_rehost_ets_setopts_2, cbif_rehost_ets_setopts_2_shim),
    ("ets", "tab2list", 1, ets_bif_tab2list, cbif_rehost_ets_tab2list_1, cbif_rehost_ets_tab2list_1_shim),
    ("ets", "whereis", 1, ets_bif_whereis, cbif_rehost_ets_whereis_1, cbif_rehost_ets_whereis_1_shim),
    ("ets", "all", 0, ets_bif_all, cbif_rehost_ets_all_0, cbif_rehost_ets_all_0_shim),
}

#[cfg(test)]
mod tests {
    use super::*;
    use dreamvm_core_heap::region::RegionOwner;

    fn create(
        reg: &CoreEtsRegistry,
        atoms: &AtomTable,
        opts: CoreEtsCreateOptions,
    ) -> Arc<CoreEtsTable> {
        let mut region = RegionOwner::with_capacity(1024, 256);
        region
            .with_heap_mut(|h| {
                reg.create_table(h, atoms, RawWord::pid(1, 0), atoms.intern("t"), opts, None)
                    .expect("create table")
                    .0
            })
            .expect("heap mut")
            .0
    }

    #[test]
    fn request_reference_ids_are_never_reused_and_exhaust_with_a_limit_error() {
        let reg = CoreEtsRegistry::new();
        let first = reg.mint_request_ref_id().expect("first id");
        assert_eq!(first, ETS_REQ_REF_FLAG | 1);
        assert_eq!(reg.mint_request_ref_id(), Ok(ETS_REQ_REF_FLAG | 2));

        // The last payload is minted once; no later call masks onto an earlier id.
        reg.inner
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .next_req_id = ETS_REF_ID_MASK;
        assert_eq!(
            reg.mint_request_ref_id(),
            Ok(ETS_REQ_REF_FLAG | ETS_REF_ID_MASK)
        );
        assert_eq!(reg.mint_request_ref_id(), Err(HeapErr::SystemLimit));
        assert_eq!(reg.mint_request_ref_id(), Err(HeapErr::SystemLimit));
    }

    #[test]
    fn reported_memory_is_the_tables_own_allocation_under_unrelated_churn() {
        let atoms = Arc::new(AtomTable::with_bootstrap());
        let reg = CoreEtsRegistry::with_atoms(Arc::clone(&atoms));
        let word = core::mem::size_of::<RawWord>();
        let adaptive = create(
            &reg,
            &atoms,
            CoreEtsCreateOptions {
                table_type: TableType::OrderedSet,
                access: AccessMode::Public,
                write_concurrency: WriteConcurrency::On,
                ..CoreEtsCreateOptions::default()
            },
        );
        let wide_hash = create(
            &reg,
            &atoms,
            CoreEtsCreateOptions {
                access: AccessMode::Public,
                write_concurrency: WriteConcurrency::On,
                decentralized_counters: false,
                ..CoreEtsCreateOptions::default()
            },
        );
        let private = create(
            &reg,
            &atoms,
            CoreEtsCreateOptions {
                access: AccessMode::Private,
                ..CoreEtsCreateOptions::default()
            },
        );
        // An adaptive ordered table allocates 64 topology stripes and 64
        // counter stripes of 128 bytes each before its first node chunk.
        assert!(adaptive.base_ets_words as usize * word > 2 * 64 * 128);
        // A hash table allocates its lock shards and their initial slot arrays.
        assert!(wide_hash.base_ets_words as usize * word > 64 * 128);
        assert!(private.base_ets_words < wide_hash.base_ets_words);
        for table in [&adaptive, &wide_hash, &private] {
            assert_eq!(
                table.base_ets_words as usize * word,
                table.inner().base_bytes() / word * word
            );
        }

        let expected: Vec<u64> = [&adaptive, &wide_hash, &private]
            .iter()
            .map(|t| t.memory_words())
            .collect();
        assert!(expected.iter().all(|&w| w >= 32));
        assert_eq!(expected[0], adaptive.base_ets_words);

        // Tables created and dropped elsewhere move the category-wide live
        // counter, never this table's reported memory.
        let stop = Arc::new(AtomicBool::new(false));
        let churn = {
            let flag = Arc::clone(&stop);
            std::thread::spawn(move || {
                while !flag.load(AtomicOrdering::Relaxed) {
                    let _bulk = EtsTable::new(EtsTableType::Bag, 1).expect("bulk table");
                    let _wide = EtsTable::new(EtsTableType::Set, 1).expect("wide table");
                }
            })
        };
        for _ in 0..200 {
            let now: Vec<u64> = [&adaptive, &wide_hash, &private]
                .iter()
                .map(|t| t.memory_words())
                .collect();
            assert_eq!(now, expected);
        }
        stop.store(true, AtomicOrdering::Relaxed);
        churn.join().expect("churn thread");
    }

    #[test]
    fn syncing_from_a_table_with_the_same_tail_is_refused() {
        // Two tables whose first dynamic names differ but whose last entry
        // agrees: only a whole-prefix comparison tells them apart.
        let ours = Arc::new(AtomTable::with_bootstrap());
        let theirs = AtomTable::with_bootstrap();
        let reg = CoreEtsRegistry::with_atoms(Arc::clone(&ours));
        ours.intern("only_in_registry_table");
        ours.intern("shared_tail");
        theirs.intern("only_in_other_table");
        theirs.intern("shared_tail");
        let err = reg.sync_atoms(&theirs).expect_err("diverged tables");
        assert_eq!(
            err.first_mismatch,
            ours.intern("only_in_registry_table") as usize
        );
        // A table that merely lags behind the registry's is refused too.
        let shorter = AtomTable::with_bootstrap();
        assert!(reg.sync_atoms(&shorter).is_err());
    }

    #[test]
    fn syncing_from_a_later_state_of_a_table_imports_only_the_new_atoms() {
        let ours = Arc::new(AtomTable::with_bootstrap());
        let reg = CoreEtsRegistry::with_atoms(Arc::clone(&ours));
        let theirs = AtomTable::with_bootstrap();
        theirs.intern("first");
        reg.sync_atoms(&theirs).expect("empty registry extends");
        assert_eq!(ours.intern("first"), theirs.intern("first"));
        theirs.intern("second");
        reg.sync_atoms(&theirs).expect("verified prefix extends");
        assert_eq!(ours.intern("second"), theirs.intern("second"));
        // The registry's own table gaining a name no one else has breaks the prefix.
        ours.intern("registry_only");
        theirs.intern("third");
        assert!(reg.sync_atoms(&theirs).is_err());
    }
}
