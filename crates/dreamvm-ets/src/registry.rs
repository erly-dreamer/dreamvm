//! ETS table registry: creation, lookup by id/name, destruction, and BIF dispatch.
//!
//! [`EtsRegistry`] is the per-VM-node table of all live ETS tables. It owns:
//! - table creation (`new` / `ets:new/2` semantics);
//! - table lookup by [`TableId`] (numeric) or by name atom (for named tables);
//! - table destruction (`ets:delete/1`); and
//! - the BIF implementations for `insert`, `lookup`, `delete`, `member`,
//!   `info`, `select`, `match_object`, `give_away`, and friends.
//!
//! `EtsRegistry` holds `Arc<Table>` entries. A [`Table`] carries its mutable
//! state in interior-mutable cells (`access` atomic, `owner`/`name`/`heir`/
//! `tid_ref` `RwLock`s) and its storage in per-variant locks, so callers deref
//! the `Arc` directly; there is no outer table-wide `RwLock`. Reads therefore
//! take only the relevant storage lock after resolving the table.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, Weak};

use dreamvm_term::{
    MagicPayload, Pid as DreamPid, Ref as DreamRef, ReprView, Term, VmIdentityDomain,
    magic_ref_counter_words, next_ref_counter,
};

use dreamvm_bif_traits::BifProcess;
use dreamvm_error::{ApplyFunContinuation, EtsFoldKind, NativeOutcome};
use num_bigint::BigInt as NumBigInt;

use crate::error::EtsError;
use crate::match_spec::{
    MatchEnv, MatchSpec, compile_match_spec, compile_match_spec_cached, term_to_list, vec_to_list,
};
use crate::owner_exit::EtsOwnerExitHook;
use crate::table::{
    AccessMode, CounterOp, HeirConfig, Stored, Table, TableOptions, TableType, WriteConcurrency,
    atom_term, pid_term,
};

#[inline]
fn callback_requested_halt<P: BifProcess + ?Sized>(
    proc: &P,
    ctx: &Option<&mut P::Ctx<'_>>,
) -> bool {
    proc.apply_fun_requested_halt(ctx.as_deref())
}

/// Structured table metadata for `ets:tab2file`, collected under a single read
/// lock by [`EtsRegistry::tab2file_meta`].
///
/// Mirrors the typed header fields `erly_ets_snapshot::EtsHeader` needs plus
/// the concurrency flags the on-disk header carries so `file2tab` restores
/// them. The shim translates this into the format-crate header without the
/// registry depending on any ETF/snapshot crate.
#[derive(Debug, Clone)]
pub struct Tab2FileMeta {
    /// The table's creation-name atom term (the `ets:new/2` first arg, or the
    /// `rename/2` name), carried for every table to match OTP's tab2file header
    /// `name`. `None` only for a registry built without a creation-name (the
    /// unit-test tables).
    pub name: Option<Term>,
    /// The table type (`set` / `bag` / `duplicate_bag` / `ordered_set`).
    pub table_type: TableType,
    /// The access protection (`public` / `protected` / `private`).
    pub access: AccessMode,
    /// Whether the table was created with the `named_table` option.
    pub named_table: bool,
    /// The 1-based key position.
    pub keypos: usize,
    /// Object count captured under the read lock (the dump's `size`).
    pub size: u64,
    /// `{read_concurrency, _}` flag, restored by `file2tab`.
    pub read_concurrency: bool,
    /// `{write_concurrency, _}` option, restored by `file2tab`. Carried as the
    /// requested tri-state so the tab2file header can record OTP's status-flag
    /// derived `ets:info/2` value (see [`crate::table::effective_write_concurrency`]).
    pub write_concurrency: WriteConcurrency,
    /// `{decentralized_counters, _}` flag, restored by `file2tab`.
    pub decentralized_counters: bool,
}

// ---------------------------------------------------------------------------
// EtsTableSnapshot -- a plain-data crashdump snapshot of one ETS table
// ---------------------------------------------------------------------------

/// A plain-data snapshot of one ETS table, suitable for inclusion in a
/// crashdump.
///
/// Produced by [`EtsRegistry::ets_snapshot`] and converted to the logging
/// layer's crashdump type at the capture site.
#[derive(Debug, Clone)]
pub struct EtsTableSnapshot {
    /// The owning PID formatted as `<N.N.N>`.
    pub owner: String,
    /// The table name (atom name for named tables; numeric id otherwise).
    pub name: String,
    /// `"set"`, `"bag"`, `"duplicate_bag"`, or `"ordered_set"`.
    pub table_type: String,
    /// Number of objects in the table at snapshot time.
    pub object_count: u64,
}

// ---------------------------------------------------------------------------
// TableId
// ---------------------------------------------------------------------------

/// An opaque ETS table identifier.
///
/// Assigned by [`EtsRegistry::new_table`] as a monotonically increasing
/// integer and used only by Rust-side registry callers. BEAM code receives an
/// Erlang reference for an anonymous table, matching OTP's `make_tid` result.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct TableId(pub u64);

impl TableId {
    /// Convert to the integer term accepted by internal registry callers.
    ///
    /// This is not the public BEAM table identifier. Use the registry's minted
    /// reference when returning a table identity to BEAM code.
    pub fn to_term(self) -> Term {
        Term::int(self.0 as i64)
    }

    /// Parse a `TableId` from a `Term`.
    ///
    /// Returns `None` if the term is not a non-negative integer.
    pub fn from_term(t: &Term) -> Option<Self> {
        if let ReprView::Int(n) = t.view()
            && n >= 0
        {
            return Some(Self(n as u64));
        }
        None
    }
}

/// Opaque payload carried by an ETS table's public magic-reference handle.
///
/// The payload survives table deletion as long as BEAM code retains the tid.
/// That lets wrapper functions distinguish a stale, structurally valid ETS tid
/// from an ordinary reference, exactly as OTP's ETS magic binary does.
#[derive(Debug)]
struct EtsTid;

type CompiledMatchSpecIndex = Mutex<HashMap<DreamRef, Weak<CompiledMatchSpec>>>;

struct CompiledMatchSpec {
    source: dreamvm_term::OffHeapTerm,
    reference: DreamRef,
    index: Weak<CompiledMatchSpecIndex>,
}

impl Drop for CompiledMatchSpec {
    fn drop(&mut self) {
        if let Some(index) = self.index.upgrade() {
            index
                .lock()
                .expect("compiled match-spec index poisoned")
                .remove(&self.reference);
        }
    }
}

// ---------------------------------------------------------------------------
// EtsRegistry
// ---------------------------------------------------------------------------

/// The per-VM ETS table registry.
///
/// All ETS operations go through here. The scheduler owns the registry behind
/// an `RwLock`: directory changes require exclusive access, while data
/// operations resolve an `Arc<Table>` through shared access and then use the
/// table's interior locks.
pub struct EtsRegistry {
    /// VM identity authority for table handles and process ownership.
    identity_domain: VmIdentityDomain,
    /// All live tables, keyed by `TableId`.
    tables: HashMap<TableId, Arc<Table>>,
    /// Named table index: atom name -> TableId.
    ///
    /// Only populated for tables created with `named_table` option.
    named: HashMap<String, TableId>,
    /// The externally-visible tid term (an Erlang reference) minted for each
    /// table at creation. This is the value `ets:new/2` returns to user code
    /// (`is_reference(Tid)` is `true`, matching OTP 27+); `tid_term_for`
    /// hands it back to BIF shims and the `ets:all/0` / `whereis` / ETS-TRANSFER
    /// surfaces.
    tid_refs: HashMap<TableId, dreamvm_term::OffHeapTerm>,
    /// Reverse index: the minted, domain-bearing tid ref -> `TableId`.
    /// `resolve` validates the reference against this registry's VM identity
    /// domain before consulting the index, so an equal-looking external or
    /// foreign-domain reference cannot acquire table authority. The
    /// integer-tid form (`TableId::to_term`) remains accepted as an internal
    /// round-trip shim for in-VM controllers that hold a `TableId` directly.
    ref_to_id: HashMap<DreamRef, TableId>,
    /// Weak same-VM reattachment index for compiled match-spec magic refs.
    ///
    /// A live magic ref owns its validated source in the term payload. This
    /// index lets an ETF-round-tripped ordinary ref recover that source without
    /// retaining it after the final payload-bearing term is dropped.
    compiled_ms: Arc<CompiledMatchSpecIndex>,
    /// Sparse reverse index for logical `safe_fixtable/2` holders.
    ///
    /// The per-table [`crate::table::Fixation`] remains authoritative for
    /// counts and timestamps. This index records only the distinct tables each
    /// process currently fixes, so process exit can clean up in O(fixed tables)
    /// rather than locking every live table.
    fixed_tables_by_pid: Mutex<HashMap<DreamPid, Vec<TableId>>>,
    /// Monotonically increasing ID counter.
    next_id: u64,
    /// Maximum number of simultaneously existing tables (`+e`).
    ///
    /// OTP defaults to 8 192 and clamps a smaller `+e` value back to that
    /// default during ETS initialization. When the table count reaches this
    /// limit, `new_table` returns `Err(EtsError::SystemLimit)`.
    max_tables: u32,
}

impl EtsRegistry {
    /// The pinned OTP default `+e` limit.
    pub const DEFAULT_MAX_TABLES: u32 = 8_192;

    /// Create an empty registry bound to one VM identity domain.
    #[must_use]
    pub fn new(identity_domain: VmIdentityDomain) -> Self {
        Self {
            identity_domain,
            tables: HashMap::new(),
            named: HashMap::new(),
            tid_refs: HashMap::new(),
            ref_to_id: HashMap::new(),
            compiled_ms: Arc::new(Mutex::new(HashMap::new())),
            fixed_tables_by_pid: Mutex::new(HashMap::new()),
            next_id: 1,
            max_tables: Self::DEFAULT_MAX_TABLES,
        }
    }

    /// Borrow this registry's VM identity authority.
    #[must_use]
    pub fn identity_domain(&self) -> &VmIdentityDomain {
        &self.identity_domain
    }

    fn local_pid(&self, pid: &DreamPid) -> Result<DreamPid, EtsError> {
        pid.local_parts(&self.identity_domain)
            .is_some()
            .then(|| pid.clone())
            .ok_or(EtsError::BadArg)
    }

    /// Set the maximum table count from `+e` / runtime configuration.
    ///
    /// OTP clamps values below [`Self::DEFAULT_MAX_TABLES`] to the default.
    pub fn set_max_tables(&mut self, limit: u32) {
        self.max_tables = limit.max(Self::DEFAULT_MAX_TABLES);
    }

    /// The configured table limit.
    pub fn max_tables(&self) -> u32 {
        self.max_tables
    }

    /// Number of live ETS tables in this registry.
    ///
    /// Used by `erlang:system_info(ets_count)` and `erlang:memory(ets)`.
    pub fn table_count(&self) -> usize {
        self.tables.len()
    }

    // -----------------------------------------------------------------------
    // ets:new/2 -- table creation
    // -----------------------------------------------------------------------

    /// Create a new ETS table.
    ///
    /// `name` is the atom name of the table (always required by `ets:new/2`;
    /// the name is used as the identifier only if `named_table` is in `opts`).
    ///
    /// Returns the [`TableId`] on success. Returns
    /// [`Err(EtsError::SystemLimit)`](EtsError::SystemLimit) when the VM-wide
    /// table count has reached `max_tables`.
    ///
    /// # Errors
    ///
    /// - [`EtsError::SystemLimit`] if the table count is at the limit.
    /// - [`EtsError::AlreadyExists`] if `named_table` is set and a table with
    ///   that name already exists.
    /// - [`EtsError::BadArg`] if the name is not an atom.
    ///
    /// # Panics
    ///
    /// Panics if the table it just inserted into `self.tables` is missing
    /// when it looks the entry back up to stamp the tid ref (`arc.set_tid_ref`).
    /// This is an internal invariant -- the insert happens unconditionally a
    /// few lines above with no intervening code that could remove it -- not a
    /// condition reachable through any public-API misuse.
    pub fn new_table(
        &mut self,
        name: Term,
        opts: TableOptions,
        owner: DreamPid,
    ) -> Result<TableId, EtsError> {
        // OTP requires an atom creation name even for anonymous tables. The
        // value remains metadata when `named_table` is absent, but its type is
        // validated unconditionally by `ets_new_2` before table allocation.
        if atom_name_str(&name).is_none() {
            return Err(EtsError::BadArg);
        }
        if owner.local_parts(&self.identity_domain).is_none()
            || matches!(
                &opts.heir,
                HeirConfig::Pid { pid, .. }
                    if pid.local_parts(&self.identity_domain).is_none()
            )
        {
            return Err(EtsError::BadArg);
        }
        // Check the +e cap before doing anything else.
        // OTP source: `erl_db.c::ets_new_2` raises EXC_SYSTEM_LIMIT when
        // `erts_no_of_ets_tables >= db_max_tabs`.
        if self.tables.len() >= self.max_tables as usize {
            return Err(EtsError::SystemLimit);
        }

        // Check for named_table conflict.
        if opts.named_table {
            let name_str = atom_name_str(&name).ok_or(EtsError::BadArg)?;
            if self.named.contains_key(name_str) {
                return Err(EtsError::AlreadyExists);
            }
        }

        let id = TableId(self.next_id);
        self.next_id += 1;

        // The creation-name (the `ets:new/2` first arg) is stored as table
        // METADATA for EVERY table -- named or not. `ets:info(T, name)` reports
        // it (OTP `erl_db.c::ets_info_2` `am_name` reads `tb->common.the_name`,
        // which `ets_new_2` sets from BIF_ARG_1 unconditionally). It is distinct
        // from the by-name LOOKUP registry (`self.named`), which is populated
        // ONLY for `named_table` tables below: an unnamed table records `myname`
        // for `ets:info` but is NOT reachable as `ets:lookup(myname, K)`.
        // Verified live against OTP 29.0.5.
        let table = Table::new_in_domain(
            id.0,
            Some(name.clone()),
            owner,
            opts.clone(),
            self.identity_domain.clone(),
        );
        let arc = Arc::new(table);

        if opts.named_table {
            let name_str = atom_name_str(&name).unwrap();
            self.named.insert(name_str.to_owned(), id);
        }
        self.tables.insert(id, arc);

        // Mint the externally-visible reference tid and index it both ways.
        // OTP `ets:new/2` returns a reference for an anonymous table (the
        // named-table return is the atom name, handled at the BIF shim).
        //
        // SHARED-CROSS-THREAD (arc A): the tid_term lives here in the
        // process-independent `EtsRegistry` (`tid_refs`, shared across every
        // scheduler thread) and is CLONED by any scheduler running
        // `ets:whereis`/`all`/`info` (`tid_term_for`). Under the `unsafe-arena`
        // flip a plain `Term::reference` boxes it non-atomic `Rc`, so two
        // schedulers concurrently clone/drop it and race the refcount -> a
        // premature free + heap-use-after-free (ASan-confirmed; see the
        // off-heap ownership section in `serving-multisched-stall.md`; the freed box
        // reused with a garbage length manifested as a ~3PB alloc abort). Mint
        // Detach it before either shared store sees it so the box is ATOMIC
        // (`Arc`) and its complete closure is heap-independent. The detached
        // wrapper is the public boundary for this invariant; a caller cannot
        // merely make an outer box atomic around process-local children.
        let er = self
            .identity_domain
            .mint_magic_ref(magic_ref_counter_words(next_ref_counter()))
            .expect("ETS tid magic-reference inputs are valid");
        self.ref_to_id.insert(er.clone(), id);
        let tid_term = dreamvm_term::OffHeapTerm::detach(&Term::magic_reference(
            er,
            MagicPayload::new(Arc::new(EtsTid)),
        ));
        self.tid_refs.insert(id, tid_term.clone());

        // Store the tid reference inside the table so `ets:info(T, id)` can
        // return it directly. OTP `erl_db.c::ets_info_2` `am_id` case:
        // `RETVAL(tb->common.id)` -- the same magic ref the BIF returned.
        // `set_tid_ref` writes the interior `RwLock`; no table-wide lock needed.
        let arc = self.tables.get(&id).expect("just inserted");
        arc.set_tid_ref(tid_term.into_term());

        Ok(id)
    }

    /// The externally-visible tid term (an Erlang reference) for a table.
    ///
    /// This is the value `ets:new/2` returns to user code for an anonymous
    /// table, and what `ets:all/0`, `ets:whereis/1`, and the ETS-TRANSFER
    /// message report. `None` only for an unknown id.
    pub fn tid_term_for(&self, id: TableId) -> Option<Term> {
        self.tid_refs.get(&id).map(|term| term.as_term().clone())
    }

    /// Whether `term` is a public ETS tid rather than an ordinary reference.
    ///
    /// A live handle can be recognized either by its typed magic payload or by
    /// the live reverse index (the latter preserves same-VM ETF reattachment).
    /// A stale handle retains only its payload, which is sufficient for wrapper
    /// functions such as `ets:tab2file/2,3` to return `{error,badtab}` instead
    /// of treating it as a structurally invalid reference.
    pub(crate) fn is_ets_tid(&self, term: &Term) -> bool {
        if term
            .magic_payload()
            .and_then(|payload| payload.downcast_ref::<EtsTid>())
            .is_some()
        {
            return true;
        }
        matches!(term.view(), ReprView::Ref(reference) if self.ref_to_id.contains_key(reference))
    }

    // -----------------------------------------------------------------------
    // Lookup by ID or name
    // -----------------------------------------------------------------------

    /// Look up a table by [`TableId`].
    pub fn get_by_id(&self, id: TableId) -> Option<Arc<Table>> {
        self.tables.get(&id).cloned()
    }

    /// Look up a table by name atom string.
    pub fn get_by_name(&self, name: &str) -> Option<Arc<Table>> {
        let id = self.named.get(name)?;
        self.tables.get(id).cloned()
    }

    /// Resolve a `Term` to an `Arc<Table>`.
    ///
    /// Accepts a reference tid (the value `ets:new/2` hands user code, N5),
    /// an integer tid (the internal round-trip form in-VM controllers build
    /// from a `TableId`), or (for named tables) an atom name.
    ///
    /// # Errors
    ///
    /// Returns [`EtsError::NoSuchTable`] if `tid_term` is a reference tid
    /// minted by a different VM identity domain, a reference/integer tid that
    /// does not resolve to a live table, an atom that does not name a live
    /// table, or a term of some other shape entirely.
    pub fn resolve(&self, tid_term: &Term) -> Result<Arc<Table>, EtsError> {
        // Try the reference tid first (the OTP-faithful external form).
        if let ReprView::Ref(r) = tid_term.view() {
            if r.local_parts(&self.identity_domain).is_none() {
                return Err(EtsError::NoSuchTable);
            }
            return self
                .ref_to_id
                .get(r)
                .and_then(|id| self.get_by_id(*id))
                .ok_or(EtsError::NoSuchTable);
        }
        // Then the integer tid (internal controller round-trip shim).
        if let Some(id) = TableId::from_term(tid_term) {
            return self.get_by_id(id).ok_or(EtsError::NoSuchTable);
        }
        // Finally a named table lookup via atom.
        if let Some(name) = atom_name_str(tid_term) {
            return self.get_by_name(name).ok_or(EtsError::NoSuchTable);
        }
        Err(EtsError::NoSuchTable)
    }

    /// Number of objects in the table identified by `tid_term`, or `None` if the
    /// table does not exist.
    ///
    /// K3: the interpreter charges `ets:select`/`match`-family reductions
    /// proportional to this count (the scan family does O(n) work over the
    /// table). OTP's `db_select` traps and `BUMP_REDS` per matched row
    /// (`erl_db.c` `ets_select_trap_1` / the `DB_BIF_*` reduction bumps); DREAM
    /// charges the scan size up front since it does the full match in one slice.
    pub fn item_count_of(&self, tid_term: &Term) -> Option<u64> {
        let arc = self.resolve(tid_term).ok()?;
        let table = &*arc;
        Some(table.item_count())
    }

    // -----------------------------------------------------------------------
    // ets:delete/1 -- destroy a table
    // -----------------------------------------------------------------------

    /// Destroy a table, removing it from the registry.
    ///
    /// OTP source: `erts/emulator/beam/erl_db.c::ets_delete_1`.
    ///
    /// # Errors
    ///
    /// Returns [`EtsError::NoSuchTable`] if `id` does not refer to a live
    /// table.
    ///
    /// # Panics
    ///
    /// Panics if the fixation index `Mutex` or the removed table's `name`
    /// `RwLock` is poisoned by an earlier panic elsewhere in the registry.
    pub fn delete_table(&mut self, id: TableId) -> Result<(), EtsError> {
        let arc = self.tables.remove(&id).ok_or(EtsError::NoSuchTable)?;
        // Registry writers are exclusive with `safe_fixtable/2`, so pruning
        // the sparse index cannot race a fix transition. Only active fixer
        // entries are visited; the live table directory is never scanned.
        self.fixed_tables_by_pid
            .get_mut()
            .unwrap()
            .retain(|_, fixed_ids| {
                fixed_ids.retain(|fixed_id| *fixed_id != id);
                !fixed_ids.is_empty()
            });
        // Remove from the by-name LOOKUP registry only for `named_table` tables.
        // EVERY table now carries a `name` term as `ets:info(T, name)` metadata,
        // but only a `named_table` was ever inserted into `self.named`. Gating on
        // `name.is_some()` here would evict a *different* live named table that
        // happens to share this unnamed table's creation-name -- the exact
        // collision that broke mnesia disc_copies creation (mnesia makes many
        // unnamed tables, several sharing a first-arg name with a real named
        // table). The `name` field is the right key for a genuinely-named table
        // (rename/2 keeps `name` and the `self.named` entry in lockstep).
        let table = &*arc;
        if table.options.named_table
            && let Some(name) = &*table.name.read().unwrap()
            && let Some(s) = atom_name_str(name.as_term())
        {
            self.named.remove(s);
        }
        // Drop the tid ref both ways so a stale ref no longer resolves.
        if let Some(tid_term) = self.tid_refs.remove(&id)
            && let ReprView::Ref(r) = tid_term.view()
            && r.local_parts(&self.identity_domain).is_some()
        {
            self.ref_to_id.remove(r);
        }
        Ok(())
    }

    /// Destroy a table, checking that the caller is allowed to do so.
    ///
    /// Per OTP semantics: `ets:delete/1` (table-destroy) requires *write
    /// access*, not ownership. `ets_delete_1` fetches the table with
    /// `DB_BIF_GET_TABLE(tb, DB_WRITE, ...)` where `DB_WRITE == DB_PUBLIC`.
    /// A `public` table therefore may be destroyed by any process (OTP then
    /// transfers ownership to the caller before freeing the table); a
    /// `protected` or `private` table may only be destroyed by its owner.
    /// A non-owner attempting to destroy a non-public table receives
    /// `error:badarg` (`EXI_ACCESS`). Verified live against OTP 29.0.5.
    ///
    /// This is the path mnesia's `mnesia_index:delete_transient_index/3`
    /// exercises: a transient index ETS table is `public`, so the dumper
    /// process (not the table owner) destroys it via `ets:delete/1`.
    ///
    /// OTP source: `erts/emulator/beam/erl_db.c::ets_delete_1` (the
    /// `DB_BIF_GET_TABLE(tb, DB_WRITE, ...)` fetch plus the post-fetch
    /// `tb->common.owner != BIF_P->common.id` ownership-transfer branch) and
    /// `db_get_table_aux` -> `handle_lacking_permission` (`!(status & what)`
    /// yields `EXI_ACCESS` for a non-owner; `DB_WRITE == DB_PUBLIC` in
    /// `erl_db_util.h:450`).
    ///
    /// # Errors
    ///
    /// Returns [`EtsError::NoSuchTable`] if `tid` does not resolve (see
    /// [`Self::resolve`]), or [`EtsError::AccessDenied`] if `caller` is not
    /// local to this registry's identity domain, or lacks write access to a
    /// `protected`/`private` table it does not own (see
    /// `Table::check_write`).
    pub fn delete(&mut self, tid: &Term, caller: &DreamPid) -> Result<Term, EtsError> {
        let arc = self.resolve(tid)?;
        {
            // Write-access check (DB_WRITE == DB_PUBLIC): a public table is
            // destroyable by any process; protected/private only by the owner.
            let t = &*arc;
            t.check_write(caller)?;
        }
        // Resolve the numeric id for delete_table.
        let id = {
            let t = &*arc;
            TableId(t.id)
        };
        self.delete_table(id)?;
        Ok(bool_term("true"))
    }

    // -----------------------------------------------------------------------
    // Owner-exit: destroy or transfer all tables owned by pid
    // -----------------------------------------------------------------------

    /// Handle process exit for `owner`.
    ///
    /// For each table owned by `owner`:
    /// - If `{heir, Pid, Data}` is configured: transfer ownership to the heir
    ///   and produce an `{'ETS-TRANSFER', Tid, FromPid, Data}` message
    ///   (returned as a Vec so the caller can route to the heir's mailbox).
    /// - Otherwise: destroy the table.
    ///
    /// Returns a list of `(heir_pid, transfer_message)` pairs for the caller
    /// to deliver.
    ///
    /// OTP source: `erts/emulator/beam/erl_db.c::db_proc_dead`
    /// (lines 1550-1650), called from the process exit path.
    ///
    /// # Panics
    ///
    /// Panics if the fixation index `Mutex`, a table's `fixation` `Mutex`, or
    /// a table's `owner`/`heir` `RwLock` is poisoned by an earlier panic
    /// elsewhere in the registry. Also panics if a `TableId` collected into
    /// `owned_ids` is missing from `self.tables` by the time the loop below
    /// looks it up again -- an internal invariant, since `&mut self` excludes
    /// any concurrent removal between the collection and the lookup.
    pub fn handle_owner_exit(&mut self, owner: &DreamPid) -> Vec<(DreamPid, Term)> {
        if owner.local_parts(&self.identity_domain).is_none() {
            return Vec::new();
        }
        // A `safe_fixtable/2` fix may be held by ANY process, not just the
        // owner, and OTP clears a process's fixes when it dies. Drain the
        // exiting process's sparse reverse-index entry before taking any table
        // fixation lock. The outer registry write lock excludes concurrent
        // `safe_fixtable/2` calls, so the index need not stay locked while the
        // affected tables are updated.
        let fixed_ids = self
            .fixed_tables_by_pid
            .get_mut()
            .unwrap()
            .remove(owner)
            .unwrap_or_default();
        for id in fixed_ids {
            if let Some(arc) = self.tables.get(&id) {
                let mut fixation = arc.fixation.lock().unwrap();
                fixation.drop_proc(owner);
                // The exiting process may have held the table's last fix, which
                // ends its safe-traversal window and releases its tombstones.
                arc.sync_fixation(&fixation);
            }
        }

        let owned_ids: Vec<TableId> = self
            .tables
            .iter()
            .filter(|(_, arc)| arc.owner.read().unwrap().eq(owner))
            .map(|(id, _)| *id)
            .collect();

        let mut transfers = Vec::new();

        for id in owned_ids {
            let heir_config = {
                let arc = self.tables.get(&id).unwrap();
                arc.heir.read().unwrap().clone()
            };

            match heir_config {
                HeirConfig::None => {
                    // Destroy the table.
                    let _ = self.delete_table(id);
                }
                HeirConfig::Pid {
                    pid: heir_pid,
                    data,
                } => {
                    // Transfer ownership to the heir.
                    {
                        let arc = self.tables.get(&id).unwrap();
                        *arc.owner.write().unwrap() = heir_pid.clone();
                    }
                    // OTP's `{heir,Pid}` shorthand stores THE_NON_VALUE and
                    // transfers ownership silently. Only the explicit
                    // `{heir,Pid,Data}` form sends `ETS-TRANSFER`.
                    if let Some(data) = data {
                        let tid_term = self.tid_term_for(id).unwrap_or_else(|| id.to_term());
                        let msg = ets_transfer_msg(tid_term, owner.clone(), data.as_term().clone());
                        transfers.push((heir_pid, msg));
                    }
                }
            }
        }

        transfers
    }

    // -----------------------------------------------------------------------
    // ets:give_away/3
    // -----------------------------------------------------------------------

    /// Transfer ownership of a table to `new_owner`.
    ///
    /// Returns the `{'ETS-TRANSFER', Tid, FromPid, GiftData}` message that
    /// must be sent to `new_owner`'s mailbox.
    ///
    /// OTP source: `erts/emulator/beam/erl_db.c::ets_give_away_3`
    /// (lines 1400-1450).
    ///
    /// # Errors
    ///
    /// See [`Self::give_away_with_transfer`], which this delegates to.
    pub fn give_away(
        &self,
        tid: &Term,
        caller: &DreamPid,
        new_owner: DreamPid,
        gift_data: Term,
    ) -> Result<Term, EtsError> {
        self.give_away_with_transfer(tid, caller, new_owner, gift_data)
            .map(|(_recipient, msg)| msg)
    }

    /// `ets:give_away/3` -- transfer ownership and surface the transfer message
    /// for the *caller* to deliver to the new owner's mailbox.
    ///
    /// OTP's `ets:give_away/3` returns `true` and sends
    /// `{'ETS-TRANSFER', Tid, FromPid, GiftData}` to the new owner
    /// (`erts/emulator/beam/erl_db.c::ets_give_away_3`). The registry (layer 7)
    /// cannot reach a mailbox, so it returns `(new_owner, message)` and the
    /// interp intercept (which holds the process table) performs the send and
    /// returns `true`. This mirrors the owner-exit heir-delivery pattern
    /// (`handle_owner_exit` returns `(heir, message)` pairs for the scheduler
    /// to deliver). The plain [`Self::give_away`] wrapper is retained for the
    /// registry unit tests, which assert on the message shape directly.
    ///
    /// Returns `NotOwner` if `caller` is not the current owner, or `Owner` if
    /// the table is being given to its current owner -- OTP raises `badarg`
    /// with cause `not_owner` / `owner` respectively (`erl_db.c::ets_give_away_3`,
    /// `EXI_NOT_OWNER` / `EXI_OWNER`).
    ///
    /// # Errors
    ///
    /// Returns [`EtsError::BadArg`] if `caller` or `new_owner` is not local
    /// to this registry's identity domain, [`EtsError::NoSuchTable`] if `tid`
    /// does not resolve (see [`Self::resolve`]), [`EtsError::NotOwner`] if
    /// `caller` does not currently own the table, or [`EtsError::Owner`] if
    /// `new_owner` already owns the table.
    ///
    /// # Panics
    ///
    /// Panics if the table's `owner` `RwLock` is poisoned by an earlier panic
    /// elsewhere in the registry.
    pub fn give_away_with_transfer(
        &self,
        tid: &Term,
        caller: &DreamPid,
        new_owner: DreamPid,
        gift_data: Term,
    ) -> Result<(DreamPid, Term), EtsError> {
        let caller = self.local_pid(caller)?;
        let new_owner = self.local_pid(&new_owner)?;
        let arc = self.resolve(tid)?;
        let id = {
            // Take the owner write lock once and do both the not-owner /
            // same-owner rejection and the transfer under it, so a concurrent
            // `give_away` cannot slip between the check and the update.
            let mut owner = arc.owner.write().unwrap();
            // OTP `ets_give_away_3` order: first reject a non-owner caller with
            // cause `not_owner` (`EXI_NOT_OWNER`), then reject giving the table
            // to its current owner with cause `owner` (`EXI_OWNER`).
            if *owner != caller {
                return Err(EtsError::NotOwner);
            }
            if *owner == new_owner {
                return Err(EtsError::Owner);
            }
            *owner = new_owner.clone();
            TableId(arc.id)
        };
        // Embed the reference tid (N5) the table was minted with.
        let tid_term = self.tid_term_for(id).unwrap_or_else(|| id.to_term());
        let msg = ets_transfer_msg(tid_term, caller, gift_data);
        Ok((new_owner, msg))
    }

    // -----------------------------------------------------------------------
    // ets:all/0
    // -----------------------------------------------------------------------

    /// Return every visible table as a Term. Named tables surface under their
    /// atom name; anonymous tables under their magic-reference tid. The
    /// ordering is unspecified (OTP itself does not guarantee an order).
    ///
    /// OTP source: `erts/emulator/beam/erl_db.c::ets_all_0`.
    ///
    /// # Panics
    ///
    /// Panics if a table's `name` `RwLock` is poisoned by an earlier panic
    /// elsewhere in the registry.
    pub fn all_table_terms(&self) -> Vec<Term> {
        let mut out: Vec<Term> = Vec::with_capacity(self.tables.len());
        for (id, arc) in &self.tables {
            let t: &Table = arc;
            // A named table reports its name atom; an anonymous one reports
            // its magic-reference tid (mirrors OTP `ets:all/0` -> table identifier,
            // which is the atom for named tables and the reference otherwise).
            //
            // Gate on `named_table`, NOT on `name.is_some()`: an unnamed table
            // also carries a metadata `name` (its `ets:info(T, name)` value,
            // and `rename/2` rewrites it), but it must still surface as its tid
            // here. OTP `ets:all/0` lists the atom only for genuinely named
            // tables; a renamed unnamed table stays a tid. Verified live on
            // OTP 29.0.5.
            match &*t.name.read().unwrap() {
                Some(name_term) if t.options.named_table => out.push(name_term.as_term().clone()),
                _ => out.push(self.tid_term_for(*id).unwrap_or_else(|| id.to_term())),
            }
        }
        out
    }

    // -----------------------------------------------------------------------
    // Crashdump / introspection snapshot
    // -----------------------------------------------------------------------

    /// Snapshot every live ETS table for crashdump capture.
    ///
    /// Returns one [`EtsTableSnapshot`] per table in an unspecified order.
    /// The snapshot is taken under each table's read-lock; ownership transfers
    /// to the caller (no live references into the registry are retained).
    ///
    /// Called at fault time (SIGUSR1, panic hook) by the L9 daemon/capture
    /// site, which converts each entry to `dreamvm_logging::crashdump::
    /// EtsTableInfo`. Layering: the raw snapshot lives here at L7 (no dep on
    /// dreamvm-logging); the conversion to the schema type happens at L9.
    ///
    /// # Panics
    ///
    /// Panics if a table's `name` or `owner` `RwLock` is poisoned by an
    /// earlier panic elsewhere in the registry.
    pub fn ets_snapshot(&self) -> Vec<EtsTableSnapshot> {
        let mut out = Vec::with_capacity(self.tables.len());
        for arc in self.tables.values() {
            let t: &Table = arc;
            // Crashdump display: a named table shows its atom name; an unnamed
            // table shows its internal numeric id in this maintainer-only
            // snapshot. Gate on `named_table`, not on
            // `name.is_some()` -- every table now carries a creation-name as
            // metadata, but the crashdump identifier for an unnamed table is its
            // tid (mirrors OTP's crashdump `=ets:` slot).
            let name = match &*t.name.read().unwrap() {
                Some(n) if t.options.named_table => format!("{}", n.as_term()),
                _ => format!("{}", t.id),
            };
            let owner = format!("{}", t.owner.read().unwrap());
            let table_type = match t.options.table_type {
                TableType::Set => "set",
                TableType::Bag => "bag",
                TableType::DuplicateBag => "duplicate_bag",
                TableType::OrderedSet => "ordered_set",
            };
            let object_count = t.item_count();
            out.push(EtsTableSnapshot {
                owner,
                name,
                table_type: table_type.to_string(),
                object_count,
            });
        }
        out
    }

    // -----------------------------------------------------------------------
    // ets:insert/2
    // -----------------------------------------------------------------------

    /// Insert one or more objects into a table.
    ///
    /// `objects` may be a single tuple or a list of tuples.
    ///
    /// OTP source: `erts/emulator/beam/erl_db.c::ets_insert_2`.
    ///
    /// # Errors
    ///
    /// Returns [`EtsError::NoSuchTable`] if `tid` does not resolve,
    /// [`EtsError::AccessDenied`] if `caller` lacks write access (see
    /// `Table::check_write`),
    /// [`EtsError::BadArg`] if `objects` is neither a tuple nor a proper list,
    /// [`EtsError::NotATuple`] if a list element is not a tuple, or
    /// [`EtsError::BadKeyPos`] if an object is shorter than the table's
    /// `keypos`.
    pub fn insert(&self, tid: &Term, caller: &DreamPid, objects: Term) -> Result<(), EtsError> {
        let arc = self.resolve(tid)?;
        let t = &*arc;
        t.check_write(caller)?;

        let objs = if matches!(objects.view(), ReprView::Tuple(_)) {
            vec![objects]
        } else {
            term_to_list(&objects).ok_or(EtsError::BadArg)?
        };

        t.insert_batch(objs)
    }

    // -----------------------------------------------------------------------
    // ets:insert_new/2
    // -----------------------------------------------------------------------

    /// Insert objects only if none of their keys already exist in the table.
    /// Returns `true` and inserts all objects on success; returns `false` and
    /// inserts NOTHING if any key is already present. Atomic w.r.t. the
    /// concurrent-write semantics of the table backend (the OTP doc-string
    /// guarantee: "Inserting all of the objects is guaranteed to be done
    /// atomically").
    ///
    /// OTP source: `erts/emulator/beam/erl_db.c::ets_insert_new_2`.
    ///
    /// # Errors
    ///
    /// Same conditions as [`Self::insert`]: [`EtsError::NoSuchTable`],
    /// [`EtsError::AccessDenied`], [`EtsError::BadArg`],
    /// [`EtsError::NotATuple`], or [`EtsError::BadKeyPos`].
    pub fn insert_new(
        &self,
        tid: &Term,
        caller: &DreamPid,
        objects: Term,
    ) -> Result<bool, EtsError> {
        let arc = self.resolve(tid)?;
        let t = &*arc;
        t.check_write(caller)?;

        let objs = if matches!(objects.view(), ReprView::Tuple(_)) {
            vec![objects]
        } else {
            term_to_list(&objects).ok_or(EtsError::BadArg)?
        };

        t.insert_new(objs)
    }

    // -----------------------------------------------------------------------
    // ets:lookup/2
    // -----------------------------------------------------------------------

    /// Look up all objects with the given key.
    ///
    /// Returns a BEAM list of objects.
    ///
    /// OTP source: `erts/emulator/beam/erl_db.c::ets_lookup_2`.
    ///
    /// # Errors
    ///
    /// Returns [`EtsError::NoSuchTable`] if `tid` does not resolve, or
    /// [`EtsError::AccessDenied`] if `caller` lacks read access (see
    /// `Table::check_read`).
    pub fn lookup(&self, tid: &Term, caller: &DreamPid, key: Term) -> Result<Term, EtsError> {
        let arc = self.resolve(tid)?;
        let t = &*arc;
        t.check_read(caller)?;
        let objects = t.lookup(&key);
        Ok(vec_to_list(objects))
    }

    // -----------------------------------------------------------------------
    // ets:lookup_element/3
    // -----------------------------------------------------------------------

    /// Return the `pos`-th element of the first object matching `key`.
    ///
    /// OTP source: `erts/emulator/beam/erl_db.c::ets_lookup_element_3`.
    ///
    /// # Errors
    ///
    /// Returns [`EtsError::NoSuchTable`] if `tid` does not resolve,
    /// [`EtsError::AccessDenied`] if `caller` lacks read access,
    /// [`EtsError::ElementNotFound`] if `pos` is `0` or past the arity of a
    /// matching object, or [`EtsError::BadKey`] if no object matches `key`.
    pub fn lookup_element(
        &self,
        tid: &Term,
        caller: &DreamPid,
        key: Term,
        pos: usize,
    ) -> Result<Term, EtsError> {
        let arc = self.resolve(tid)?;
        let t = &*arc;
        t.check_read(caller)?;
        t.lookup_element(&key, pos)
    }

    // -----------------------------------------------------------------------
    // ets:member/2
    // -----------------------------------------------------------------------

    /// Return the atom `true` or `false` for key membership.
    ///
    /// OTP source: `erts/emulator/beam/erl_db.c::ets_member_2`.
    ///
    /// # Errors
    ///
    /// Returns [`EtsError::NoSuchTable`] if `tid` does not resolve, or
    /// [`EtsError::AccessDenied`] if `caller` lacks read access.
    pub fn member(&self, tid: &Term, caller: &DreamPid, key: Term) -> Result<Term, EtsError> {
        let arc = self.resolve(tid)?;
        let t = &*arc;
        t.check_read(caller)?;
        let found = t.member(&key);
        Ok(atom_term(if found { "true" } else { "false" }))
    }

    // -----------------------------------------------------------------------
    // ets:delete/1 (table) -- via registry method above
    // ets:delete/2 (key)
    // -----------------------------------------------------------------------

    /// Delete all objects with the given key.
    ///
    /// Returns atom `true`.
    ///
    /// OTP source: `erts/emulator/beam/erl_db.c::ets_delete_2`.
    ///
    /// # Errors
    ///
    /// Returns [`EtsError::NoSuchTable`] if `tid` does not resolve, or
    /// [`EtsError::AccessDenied`] if `caller` lacks write access.
    pub fn delete_key(&self, tid: &Term, caller: &DreamPid, key: Term) -> Result<Term, EtsError> {
        let arc = self.resolve(tid)?;
        let t = &*arc;
        t.check_write(caller)?;
        t.delete_key(&key);
        Ok(atom_term("true"))
    }

    // -----------------------------------------------------------------------
    // ets:delete_object/2
    // -----------------------------------------------------------------------

    /// Delete a specific object.
    ///
    /// Returns atom `true`.
    ///
    /// OTP source: `erts/emulator/beam/erl_db.c::ets_delete_object_2`.
    ///
    /// # Errors
    ///
    /// Returns [`EtsError::NoSuchTable`] if `tid` does not resolve,
    /// [`EtsError::AccessDenied`] if `caller` lacks write access,
    /// [`EtsError::NotATuple`] if `obj` is not a tuple, or
    /// [`EtsError::BadKeyPos`] if `obj` is shorter than the table's `keypos`.
    pub fn delete_object(
        &self,
        tid: &Term,
        caller: &DreamPid,
        obj: Term,
    ) -> Result<Term, EtsError> {
        let arc = self.resolve(tid)?;
        let t = &*arc;
        t.check_write(caller)?;
        t.delete_object(&obj)?;
        Ok(atom_term("true"))
    }

    // -----------------------------------------------------------------------
    // ets:first/1, ets:next/2, ets:last/1, ets:prev/2
    // -----------------------------------------------------------------------

    /// Return the first key or `'$end_of_table'`.
    ///
    /// OTP source: `erl_db.c::ets_first_1`.
    ///
    /// # Errors
    ///
    /// Returns [`EtsError::NoSuchTable`] if `tid` does not resolve, or
    /// [`EtsError::AccessDenied`] if `caller` lacks read access.
    pub fn first(&self, tid: &Term, caller: &DreamPid) -> Result<Term, EtsError> {
        let arc = self.resolve(tid)?;
        let t = &*arc;
        t.check_read(caller)?;
        Ok(t.first().unwrap_or_else(end_of_table))
    }

    /// Return the next key after `key`, or `'$end_of_table'`.
    ///
    /// OTP source: `erl_db.c::ets_next_2`.
    ///
    /// # Errors
    ///
    /// Returns [`EtsError::BadArg`] when a hash-backed table does not contain
    /// `key`, [`EtsError::NoSuchTable`] if `tid` does not resolve, or
    /// [`EtsError::AccessDenied`] if `caller` lacks read access. Ordered tables
    /// accept a missing key and search for its ordered successor.
    pub fn next(&self, tid: &Term, caller: &DreamPid, key: Term) -> Result<Term, EtsError> {
        let arc = self.resolve(tid)?;
        let t = &*arc;
        t.check_read(caller)?;
        Ok(t.next_checked(&key)?.unwrap_or_else(end_of_table))
    }

    /// Return the last key or `'$end_of_table'`.
    ///
    /// OTP source: `erl_db.c::ets_last_1`.
    ///
    /// # Errors
    ///
    /// Returns [`EtsError::NoSuchTable`] if `tid` does not resolve, or
    /// [`EtsError::AccessDenied`] if `caller` lacks read access.
    pub fn last(&self, tid: &Term, caller: &DreamPid) -> Result<Term, EtsError> {
        let arc = self.resolve(tid)?;
        let t = &*arc;
        t.check_read(caller)?;
        Ok(t.last().unwrap_or_else(end_of_table))
    }

    /// Return the previous key before `key`, or `'$end_of_table'`.
    ///
    /// OTP source: `erl_db.c::ets_prev_2`.
    ///
    /// # Errors
    ///
    /// Returns [`EtsError::BadArg`] when a hash-backed table does not contain
    /// `key`, [`EtsError::NoSuchTable`] if `tid` does not resolve, or
    /// [`EtsError::AccessDenied`] if `caller` lacks read access. Ordered tables
    /// accept a missing key and search for its ordered predecessor.
    pub fn prev(&self, tid: &Term, caller: &DreamPid, key: Term) -> Result<Term, EtsError> {
        let arc = self.resolve(tid)?;
        let t = &*arc;
        t.check_read(caller)?;
        Ok(t.prev_checked(&key)?.unwrap_or_else(end_of_table))
    }

    // -----------------------------------------------------------------------
    // ets:first_lookup/1, ets:last_lookup/1, ets:next_lookup/2,
    // ets:prev_lookup/2 (OTP 25+)
    //
    // Each returns `{Key, [Object]}` for the key reached, or the atom
    // `'$end_of_table'` when the traversal has no further key. They are the
    // single-pass equivalent of `first/1`+`lookup/2` etc.: the returned object
    // list is ALWAYS a proper list, even for `set`/`ordered_set` (one element),
    // and carries every object for `bag`/`duplicate_bag`. They reuse the same
    // navigation + lookup machinery as the plain iterators -- no parallel
    // cursor.
    //
    // OTP source: `ets.erl::first_lookup/1` (line 471), `last_lookup/1`
    // (851), `next_lookup/2` (1472), `prev_lookup/2` (1523) -- each a
    // BIF-backed combined traverse+get; the spec is `{Key, [Object]} |
    // '$end_of_table'`.
    // -----------------------------------------------------------------------

    /// Return `{Key, [Object]}` for the first key, or `'$end_of_table'`.
    ///
    /// OTP source: `ets.erl::first_lookup/1`.
    ///
    /// # Errors
    ///
    /// Returns [`EtsError::NoSuchTable`] if `tid` does not resolve, or
    /// [`EtsError::AccessDenied`] if `caller` lacks read access.
    pub fn first_lookup(&self, tid: &Term, caller: &DreamPid) -> Result<Term, EtsError> {
        let arc = self.resolve(tid)?;
        let t = &*arc;
        t.check_read(caller)?;
        Ok(key_lookup_pair(t.first_lookup()))
    }

    /// Return `{Key, [Object]}` for the last key, or `'$end_of_table'`.
    ///
    /// OTP source: `ets.erl::last_lookup/1`.
    ///
    /// # Errors
    ///
    /// Returns [`EtsError::NoSuchTable`] if `tid` does not resolve, or
    /// [`EtsError::AccessDenied`] if `caller` lacks read access.
    pub fn last_lookup(&self, tid: &Term, caller: &DreamPid) -> Result<Term, EtsError> {
        let arc = self.resolve(tid)?;
        let t = &*arc;
        t.check_read(caller)?;
        Ok(key_lookup_pair(t.last_lookup()))
    }

    /// Return `{NextKey, [Object]}` for the key after `key`, or
    /// `'$end_of_table'`.
    ///
    /// The objects belong to the RETURNED key, not the input key (which may
    /// not even be present -- OTP returns the successor of a missing key for
    /// ordered tables).
    ///
    /// OTP source: `ets.erl::next_lookup/2`.
    ///
    /// # Errors
    ///
    /// Returns [`EtsError::BadArg`] when a hash-backed table does not contain
    /// `key`, [`EtsError::NoSuchTable`] if `tid` does not resolve, or
    /// [`EtsError::AccessDenied`] if `caller` lacks read access. Ordered tables
    /// accept a missing key and search for its ordered successor.
    pub fn next_lookup(&self, tid: &Term, caller: &DreamPid, key: Term) -> Result<Term, EtsError> {
        let arc = self.resolve(tid)?;
        let t = &*arc;
        t.check_read(caller)?;
        Ok(key_lookup_pair(t.next_lookup_checked(&key)?))
    }

    /// Return `{PrevKey, [Object]}` for the key before `key`, or
    /// `'$end_of_table'`.
    ///
    /// OTP source: `ets.erl::prev_lookup/2`.
    ///
    /// # Errors
    ///
    /// Returns [`EtsError::BadArg`] when a hash-backed table does not contain
    /// `key`, [`EtsError::NoSuchTable`] if `tid` does not resolve, or
    /// [`EtsError::AccessDenied`] if `caller` lacks read access. Ordered tables
    /// accept a missing key and search for its ordered predecessor.
    pub fn prev_lookup(&self, tid: &Term, caller: &DreamPid, key: Term) -> Result<Term, EtsError> {
        let arc = self.resolve(tid)?;
        let t = &*arc;
        t.check_read(caller)?;
        Ok(key_lookup_pair(t.prev_lookup_checked(&key)?))
    }

    // -----------------------------------------------------------------------
    // ets:delete_all_objects/1
    // -----------------------------------------------------------------------

    /// Clear every object from the table while keeping the table.
    ///
    /// Returns the atom `true`. Unlike `delete/1` (which destroys the table),
    /// the table identity, options, ownership, and name survive; only the
    /// objects are removed, so `ets:info(T, size)` becomes `0` and a
    /// subsequent insert succeeds. Requires write access.
    ///
    /// OTP source: `ets.erl::delete_all_objects/1` (line 387) -> the
    /// `ets:internal_delete_all/2` BIF -> `erl_db.c::ets_internal_delete_all_2`.
    ///
    /// # Errors
    ///
    /// Returns [`EtsError::NoSuchTable`] if `tid` does not resolve, or
    /// [`EtsError::AccessDenied`] if `caller` lacks write access.
    pub fn delete_all_objects(&self, tid: &Term, caller: &DreamPid) -> Result<Term, EtsError> {
        let arc = self.resolve(tid)?;
        let t = &*arc;
        t.check_write(caller)?;
        let _ = t.clear();
        Ok(atom_term("true"))
    }

    /// Execute the exported `ets:internal_delete_all/2` protocol.
    ///
    /// An `undefined` holder starts the atomic deletion and returns the exact
    /// number of objects removed. Any other holder is the continuation return
    /// path: OTP has already completed the cooperative deletion before the
    /// trapped BIF is re-entered, so it returns that holder unchanged without
    /// touching storage. DREAM completes the bounded local deletion in one
    /// call, but preserves this directly observable continuation contract.
    ///
    /// OTP source: `erl_db.c::ets_internal_delete_all_2`.
    ///
    /// # Errors
    ///
    /// Returns [`EtsError::NoSuchTable`] if `tid` does not resolve, or
    /// [`EtsError::AccessDenied`] if `caller` lacks write access. The
    /// continuation holder itself is deliberately not validated, matching
    /// OTP's exported internal return path.
    pub fn internal_delete_all(
        &self,
        tid: &Term,
        caller: &DreamPid,
        holder: &Term,
    ) -> Result<Term, EtsError> {
        let arc = self.resolve(tid)?;
        let table = &*arc;
        table.check_write(caller)?;
        if matches!(holder.view(), ReprView::Atom(atom) if atom.atom().as_str() == "undefined") {
            let removed = table.clear();
            Ok(Term::bigint_or_int(NumBigInt::from(removed)))
        } else {
            Ok(holder.clone())
        }
    }

    // -----------------------------------------------------------------------
    // ets:tab2list/1
    // -----------------------------------------------------------------------

    /// Return all objects as a BEAM list.
    ///
    /// OTP source: `erl_db.c::ets_tab2list_1`.
    ///
    /// # Errors
    ///
    /// Returns [`EtsError::NoSuchTable`] if `tid` does not resolve, or
    /// [`EtsError::AccessDenied`] if `caller` lacks read access.
    pub fn tab2list(&self, tid: &Term, caller: &DreamPid) -> Result<Term, EtsError> {
        let arc = self.resolve(tid)?;
        let t = &*arc;
        t.check_read(caller)?;
        let objects = t.tab2list();
        Ok(vec_to_list(objects))
    }

    /// Collect the structured metadata and objects needed to serialise a table
    /// via `ets:tab2file`, in a single read-locked pass.
    ///
    /// The returned metadata carries the typed header fields (name,
    /// type, protection, named_table, keypos, size) plus the concurrency flags
    /// the on-disk header round-trips; `objects` is the table's contents in
    /// `tab2list` order. The shim turns this into an `erly_ets_snapshot`
    /// header + object stream. Keeping the erly/ETF conversion in the shim
    /// keeps the registry free of format-crate dependencies.
    ///
    /// `size` is the object count captured under the same read lock, matching
    /// OTP's `ets:info(Tab)` snapshot taken before the dump (`ets.erl:2880`).
    ///
    /// # Errors
    ///
    /// Returns [`EtsError::NoSuchTable`] if `tid` does not resolve, or
    /// [`EtsError::AccessDenied`] if `caller` lacks read access.
    ///
    /// # Panics
    ///
    /// Panics if the table's `name` `RwLock` is poisoned by an earlier panic
    /// elsewhere in the registry.
    pub fn tab2file_meta(
        &self,
        tid: &Term,
        caller: &DreamPid,
    ) -> Result<(Tab2FileMeta, Vec<Term>), EtsError> {
        let arc = self.resolve(tid)?;
        let t = &*arc;
        t.check_read(caller)?;
        let objects = t.tab2list();
        let meta = Tab2FileMeta {
            name: t
                .name
                .read()
                .unwrap()
                .as_ref()
                .map(|name| name.as_term().clone()),
            table_type: t.options.table_type,
            access: AccessMode::from_u8(t.access.load(std::sync::atomic::Ordering::Acquire)),
            named_table: t.options.named_table,
            keypos: t.options.keypos,
            size: objects.len() as u64,
            read_concurrency: t.options.read_concurrency,
            write_concurrency: t.options.write_concurrency,
            decentralized_counters: t.options.decentralized_counters,
        };
        Ok((meta, objects))
    }

    // -----------------------------------------------------------------------
    // ets:info/1 and ets:info/2
    // -----------------------------------------------------------------------

    /// Return a keyword list of table info.
    ///
    /// OTP source: `erl_db.c::ets_info_1`.
    ///
    /// # Errors
    ///
    /// Returns [`EtsError::NoSuchTable`] if `tid` does not resolve.
    pub fn info_all(&self, tid: &Term, _caller: &DreamPid) -> Result<Term, EtsError> {
        let arc = self.resolve(tid)?;
        let t = &*arc;
        let items = t.info_items();
        let pairs: Vec<Term> = items
            .into_iter()
            .map(|(k, v)| Term::tuple(vec![atom_term(k), v]))
            .collect();
        Ok(vec_to_list(pairs))
    }

    /// Return the value for a specific info key, or `Err(EtsError::BadArg)` for
    /// an unknown key on a live table.
    ///
    /// OTP `erl_db.c::ets_info_2` dispatches on a fixed set of known atoms. Any
    /// atom not in that set falls through to `BIF_ERROR(BADARG)`. Two distinct
    /// cases:
    ///   - table does not exist -> `Err(EtsError::NoSuchTable)` (caller maps to
    ///     atom `undefined`; see `shim_info_2`)
    ///   - table exists + unknown key -> `Err(EtsError::BadArg)` -> `badarg`
    ///
    /// Verified on OTP 29.0.5:
    ///   T = ets:new(t,[]), catch ets:info(T, no_such_key) -> {'EXIT',{badarg,...}}
    ///
    /// The `stats` and `binary` items are intentionally absent from
    /// [`Self::info_all`], matching OTP's `info/1` proplist. `stats` exposes
    /// backend geometry in OTP's internal tuple shape; `binary` describes the
    /// refcounted roots structurally retained by the table's objects.
    ///
    /// # Errors
    ///
    /// Returns [`EtsError::NoSuchTable`] if `tid` does not resolve, or
    /// [`EtsError::BadArg`] if `key` is not a recognised info key.
    pub fn info_item(&self, tid: &Term, _caller: &DreamPid, key: &str) -> Result<Term, EtsError> {
        let arc = self.resolve(tid)?;
        let t = &*arc;
        t.info_item(key).ok_or(EtsError::BadArg)
    }

    // -----------------------------------------------------------------------
    // ets:select/2 -- match-spec query
    // -----------------------------------------------------------------------

    /// Run a compiled match spec over the table.
    ///
    /// Uses the match-spec cache, applies the compiled spec to each candidate,
    /// and returns a BEAM list of results. A bound key or ordered key range can
    /// narrow the candidate set before evaluation.
    ///
    /// OTP source: `erl_db.c::ets_select_2`; per-backend
    /// `db_select_hash` / `db_select_tree`.
    ///
    /// # Errors
    ///
    /// Returns [`EtsError::BadArg`] if `spec_term` is malformed,
    /// [`EtsError::SystemLimit`] if compilation crosses the recursion bound,
    /// [`EtsError::NoSuchTable`] if `tid` does not resolve, or
    /// [`EtsError::AccessDenied`] if `caller` lacks read access.
    pub fn select(
        &self,
        tid: &Term,
        caller: &DreamPid,
        spec_term: &Term,
    ) -> Result<Term, EtsError> {
        let arc = self.resolve(tid)?;
        let t = &*arc;
        t.check_read(caller)?;
        let ms = compile_match_spec_cached(spec_term).map_err(EtsError::from)?;
        let env = MatchEnv::for_caller(pid_term(self.local_pid(caller)?));
        // Keyed fast paths, narrowest first (all behavior-identical -- each
        // yields a SUPERSET of matching candidates that the spec then filters):
        //   1. ordered_set key RANGE: guards bound the key var -> BTree range
        //      scan (only the in-range slice, not the whole table).
        //   2. bound KEY: the spec pins the key to a literal -> single lookup.
        //   3. else: full scan.
        let results = run_spec(t, &ms, &env);
        Ok(vec_to_list(results))
    }

    // -----------------------------------------------------------------------
    // ets:select/3 -- batched match-spec query with a result limit
    // -----------------------------------------------------------------------

    /// Run a compiled match spec over the table, returning at most `limit`
    /// results plus a continuation, or `'$end_of_table'`.
    ///
    /// Returns `{Results, Continuation}` when at least one object matches, or
    /// the atom `'$end_of_table'` when the whole table is scanned with no
    /// match (matching OTP's contract: `ets:select/3` returns
    /// `'$end_of_table'` rather than `{[], Cont}` when nothing matches).
    ///
    /// # Continuation model
    ///
    /// OTP's continuation is an opaque term the caller passes back to
    /// `select/1`; its internal shape is unspecified and no correct program
    /// inspects it (`lib/stdlib/src/ets.erl::select/3` spec). DREAM snapshots
    /// the full match result on the first call and threads the *remaining*
    /// results through the continuation. This is sound because OTP explicitly
    /// leaves concurrent modification during a `select` traversal unspecified
    /// (objects must be fixated via `safe_fixtable` for a stable view), and
    /// the snapshot supplies a stable view without retaining a table lock. The
    /// observable batching contract is identical to OTP's.
    ///
    /// OTP source: `erl_db.c::ets_select_3`; per-backend `db_select_chunk`.
    ///
    /// # Errors
    ///
    /// Returns [`EtsError::BadArg`] if `spec_term` is malformed or `limit` is
    /// not positive, [`EtsError::SystemLimit`] if compilation crosses the
    /// recursion bound, [`EtsError::NoSuchTable`] if `tid` does not resolve,
    /// or [`EtsError::AccessDenied`] if `caller` lacks read access.
    pub fn select3(
        &self,
        tid: &Term,
        caller: &DreamPid,
        spec_term: &Term,
        limit: &Term,
    ) -> Result<Term, EtsError> {
        let arc = self.resolve(tid)?;
        let t = &*arc;
        t.check_read(caller)?;
        let limit = positive_select_limit(limit)?;
        let ms = compile_match_spec_cached(spec_term).map_err(EtsError::from)?;
        let env = MatchEnv::for_caller(pid_term(self.local_pid(caller)?));
        // Keyed fast paths, narrowest first (identical to `select/2`): the
        // candidate set is a superset the spec re-filters, and both keyed paths
        // preserve the ascending key order `batch_results` paginates over
        // (range_objects walks the BTree in order; a bound-key lookup is a
        // single key's objects).
        let all = run_spec(t, &ms, &env);
        Ok(batch_results(all, limit))
    }

    /// Resume a batched `select/3` traversal from a continuation produced by
    /// [`EtsRegistry::select3`] or a previous `select/1` call.
    ///
    /// Returns the next `{Results, Continuation}` batch, or `'$end_of_table'`
    /// when the continuation is exhausted.
    ///
    /// The atom `'$end_of_table'` is itself a valid terminal continuation:
    /// `ets:select('$end_of_table')` returns `'$end_of_table'` rather than
    /// raising (probed live on OTP 29.0.5), which matters now that a short
    /// last page embeds `'$end_of_table'` directly in the continuation slot
    /// (using the same batching helper as the initial selection).
    ///
    /// OTP source: `erl_db.c::ets_select_1` (the `select/1` continuation BIF).
    ///
    /// # Errors
    ///
    /// Returns [`EtsError::BadArg`] if `cont` is not `'$end_of_table'` and
    /// does not decode as a continuation produced by this registry (see
    /// `decode_continuation`).
    pub fn select_continue(&self, cont: &Term) -> Result<Term, EtsError> {
        if atom_name_str(cont) == Some("$end_of_table") {
            return Ok(atom_term("$end_of_table"));
        }
        let (remaining, limit) = decode_continuation(cont).ok_or(EtsError::BadArg)?;
        Ok(batch_results(remaining, limit))
    }

    // -----------------------------------------------------------------------
    // ets:select_reverse/2,3,1 -- reverse-ordered match-spec query
    // -----------------------------------------------------------------------

    /// Return all objects matching `spec_term` in reverse traversal order.
    ///
    /// For `ordered_set`: objects are yielded in descending key order (largest
    /// key first). For all other table types (`set`, `bag`, `duplicate_bag`):
    /// the result is identical to `select/2` -- OTP does not define a
    /// meaningful reverse for unordered hash tables.
    ///
    /// OTP source: `erts/emulator/beam/erl_db.c::ets_select_reverse_2` (NIF);
    /// the tree backend (`erl_db_tree.c`) traverses in reverse key order; the
    /// hash backend (`erl_db_hash.c`) returns an identical result to forward
    /// select.
    /// OTP doc: `lib/stdlib/src/ets.erl:1932-1938` -- "for table type
    /// `ordered_set` traversing is done starting at the last object in Erlang
    /// term order and moves to the first. For all other table types, the return
    /// value is identical to that of `select/2`."
    ///
    /// # Errors
    ///
    /// Returns [`EtsError::BadArg`] if `spec_term` is malformed,
    /// [`EtsError::SystemLimit`] if compilation crosses the recursion bound,
    /// [`EtsError::NoSuchTable`] if `tid` does not resolve, or
    /// [`EtsError::AccessDenied`] if `caller` lacks read access.
    pub fn select_reverse(
        &self,
        tid: &Term,
        caller: &DreamPid,
        spec_term: &Term,
    ) -> Result<Term, EtsError> {
        let arc = self.resolve(tid)?;
        let t = &*arc;
        t.check_read(caller)?;
        let ms = compile_match_spec_cached(spec_term).map_err(EtsError::from)?;
        let env = MatchEnv::for_caller(pid_term(self.local_pid(caller)?));
        let is_ordered = t.options.table_type.is_ordered();
        // Keyed fast paths (see `select`): ordered_set RANGE, then bound KEY,
        // then full scan. range_objects yields ascending order; the
        // descending-order reverse below still applies, so the result matches a
        // full scan + reverse.
        let mut results = run_spec(t, &ms, &env);
        // For ordered_set, OTP returns results in descending key order.
        // tab2list() for BTree already comes out ascending; reverse to descend.
        // For hash tables the result is identical to select/2 per OTP docs.
        if is_ordered {
            results.reverse();
        }
        Ok(vec_to_list(results))
    }

    /// Paginated reverse match-spec query.
    ///
    /// Returns the first `limit` matching objects in reverse traversal order
    /// plus a continuation, or `'$end_of_table'` when nothing matches.
    ///
    /// For `ordered_set`: traversal starts at the last (largest) key and moves
    /// toward the first; each page delivers objects in descending key order.
    /// For other table types: identical to `select3/4`.
    ///
    /// The continuation is an opaque term suitable for passing to
    /// [`EtsRegistry::select_reverse_continue`]. DREAM snapshots the full
    /// reverse-ordered result on the first call and pages through it, matching
    /// OTP's observable batching contract.
    ///
    /// OTP source: `erts/emulator/beam/erl_db.c::ets_select_reverse_3` (NIF).
    /// OTP doc: `lib/stdlib/src/ets.erl:1962-1970`.
    ///
    /// # Errors
    ///
    /// Returns [`EtsError::BadArg`] if `limit` is not positive or `spec_term`
    /// is malformed, [`EtsError::SystemLimit`] if compilation crosses the
    /// recursion bound, [`EtsError::NoSuchTable`] if `tid` does not resolve,
    /// or [`EtsError::AccessDenied`] if `caller` lacks read access.
    pub fn select_reverse3(
        &self,
        tid: &Term,
        caller: &DreamPid,
        spec_term: &Term,
        limit: &Term,
    ) -> Result<Term, EtsError> {
        let arc = self.resolve(tid)?;
        let t = &*arc;
        t.check_read(caller)?;
        let limit = positive_select_limit(limit)?;
        let ms = compile_match_spec_cached(spec_term).map_err(EtsError::from)?;
        let is_ordered = t.options.table_type.is_ordered();
        let env = MatchEnv::for_caller(pid_term(self.local_pid(caller)?));
        // Keyed fast paths, narrowest first (identical to `select/2`). The
        // candidate set is a superset the spec re-filters; range_objects yields
        // ascending key order, which the `is_ordered` reverse below turns into
        // the descending order `select_reverse/3` promises.
        let mut results = run_spec(t, &ms, &env);
        if is_ordered {
            results.reverse();
        }
        Ok(batch_results(results, limit))
    }

    /// Continue a paginated `select_reverse/3` traversal.
    ///
    /// Accepts a continuation produced by [`EtsRegistry::select_reverse3`] or a
    /// previous `select_reverse/1` call. Returns the next batch + continuation,
    /// or `'$end_of_table'`.
    ///
    /// DREAM's `select_reverse/3` continuation is structurally identical to the
    /// `select/3` continuation (both are `{tag, remaining, limit}` tuples with
    /// the data already in the desired order). This shares the
    /// `select_continue` decoder.
    ///
    /// OTP source: `erts/emulator/beam/erl_db.c::ets_select_reverse_1` (NIF).
    /// OTP doc: `lib/stdlib/src/ets.erl:1998-2003`.
    ///
    /// # Errors
    ///
    /// See [`Self::select_continue`], which this delegates to.
    pub fn select_reverse_continue(&self, cont: &Term) -> Result<Term, EtsError> {
        // The continuation format is identical to select/1; the data is already
        // ordered correctly (reversed at select_reverse3 time).
        self.select_continue(cont)
    }

    // -----------------------------------------------------------------------
    // ets:slot/2 -- slot-indexed table access
    // -----------------------------------------------------------------------

    /// Return all objects in virtual slot `I` of the table, or `'$end_of_table'`
    /// at the sentinel slot.
    ///
    /// For `ordered_set`: slot I is the I-th object in ascending key order
    /// (0-indexed). `slot(T, size(T))` returns `'$end_of_table'`.
    ///
    /// For hash-backed tables (`set`, `bag`, `duplicate_bag`): DREAM models
    /// one virtual slot per physical key position in backend iteration order.
    /// Each slot contains all objects for that key (one for `set`, potentially
    /// many for `bag` and `duplicate_bag`). A pseudo-deleted key retained by
    /// `safe_fixtable/2` occupies an empty slot until unfix, preserving the
    /// numeric cursor while the caller deletes during traversal.
    ///
    /// Raises `badarg` for negative I, non-integer I, or I past the sentinel.
    ///
    /// OTP source:
    /// - `erts/emulator/beam/erl_db.c::ets_slot_2` (line 3739): dispatches to
    ///   per-backend `db_slot`; non-integer or out-of-range raises badarg via
    ///   `DB_ERROR_BADPARAM`.
    /// - Hash: `erl_db_hash.c::db_slot_hash` (line 1733): `slot < nactive` ->
    ///   bucket list; `slot == nactive` -> `am_EOT`; else badarg.
    /// - Tree: `erl_db_tree.c::db_slot_tree_common` (line 1139): n-th node in
    ///   key order; `slot == NITEMS` -> `am_EOT`; else badarg.
    ///
    /// OTP doc: `lib/stdlib/src/ets.erl:2027-2054`.
    ///
    /// # Errors
    ///
    /// Returns [`EtsError::BadArg`] if `slot_term` is not a non-negative
    /// integer or is past the table's sentinel slot, [`EtsError::NoSuchTable`]
    /// if `tid` does not resolve, or [`EtsError::AccessDenied`] if `caller`
    /// lacks read access.
    pub fn slot(&self, tid: &Term, caller: &DreamPid, slot_term: &Term) -> Result<Term, EtsError> {
        // OTP: non-integer or negative slot raises badarg immediately.
        let slot_idx = match slot_term.view() {
            ReprView::Int(n) if n >= 0 => n as u64,
            _ => return Err(EtsError::BadArg),
        };
        let arc = self.resolve(tid)?;
        let t = &*arc;
        t.check_read(caller)?;
        match t.objects_at_virtual_slot(slot_idx)? {
            None => Ok(atom_term("$end_of_table")),
            Some(objs) => Ok(vec_to_list(objs)),
        }
    }

    // -----------------------------------------------------------------------
    // ets:select_delete/2 -- match-spec delete
    // -----------------------------------------------------------------------

    /// Delete every object whose match-spec body evaluates to the atom `true`,
    /// returning the number of objects deleted as an integer `Term`.
    ///
    /// OTP source: `erl_db.c::ets_internal_select_delete_2`; the deletion rule
    /// (body result must be `am_true`) lives in
    /// `erl_db_hash.c::select_delete_on_match_res` (line 2622).
    ///
    /// # Errors
    ///
    /// Returns [`EtsError::BadArg`] if `spec_term` is malformed,
    /// [`EtsError::SystemLimit`] if compilation crosses the recursion bound,
    /// [`EtsError::NoSuchTable`] if `tid` does not resolve, or
    /// [`EtsError::AccessDenied`] if `caller` lacks write access.
    pub fn select_delete(
        &self,
        tid: &Term,
        caller: &DreamPid,
        spec_term: &Term,
    ) -> Result<Term, EtsError> {
        let arc = self.resolve(tid)?;
        let t = &*arc;
        t.check_write(caller)?;
        let ms = compile_match_spec_cached(spec_term).map_err(EtsError::from)?;
        let env = MatchEnv::for_caller(pid_term(self.local_pid(caller)?));
        let deleted = t.select_delete(&ms, &env);
        Ok(Term::int(deleted))
    }

    // -----------------------------------------------------------------------
    // ets:match_delete/2 -- pattern delete
    // -----------------------------------------------------------------------

    /// Delete every object matching `pattern`, returning the atom `true`.
    ///
    /// Equivalent to `ets:select_delete(Tab, [{Pattern, [], [true]}])`.
    ///
    /// OTP source: `lib/stdlib/src/ets.erl::match_delete/2`.
    ///
    /// # Errors
    ///
    /// Returns [`EtsError::BadArg`] if the derived match spec is malformed,
    /// [`EtsError::SystemLimit`] if compilation crosses the recursion bound,
    /// [`EtsError::NoSuchTable`] if `tid` does not resolve, or
    /// [`EtsError::AccessDenied`] if `caller` lacks write access.
    pub fn match_delete(
        &self,
        tid: &Term,
        caller: &DreamPid,
        pattern: &Term,
    ) -> Result<Term, EtsError> {
        // match_delete(Tab, Pattern) == select_delete(Tab, [{Pattern,[],[true]}]).
        let spec_term = build_match_delete_spec(pattern);
        let arc = self.resolve(tid)?;
        let t = &*arc;
        t.check_write(caller)?;
        let ms = compile_match_spec_cached(&spec_term).map_err(EtsError::from)?;
        let env = MatchEnv::for_caller(pid_term(self.local_pid(caller)?));
        let _ = t.match_delete(&ms, &env);
        Ok(atom_term("true"))
    }

    // -----------------------------------------------------------------------
    // ets:match/2 -- pattern match (simplified select)
    // -----------------------------------------------------------------------

    /// Run a match pattern over the table, returning a list of binding lists.
    ///
    /// Each matched object yields a list of bound `'$N'` variable values in
    /// order. This is the same as `select/2` with a `'$$'` result expression.
    ///
    /// OTP source: `erl_db.c::ets_match_2`.
    ///
    /// # Errors
    ///
    /// See [`Self::select`], which this delegates to after lifting `pattern`
    /// into a match spec.
    pub fn match_pattern(
        &self,
        tid: &Term,
        caller: &DreamPid,
        pattern: &Term,
    ) -> Result<Term, EtsError> {
        // Build a match spec: [{pattern, [], '$$'}]
        let spec_term = build_dollar_dollar_spec(pattern);
        self.select(tid, caller, &spec_term)
    }

    // -----------------------------------------------------------------------
    // ets:match_object/2 -- return full objects matching a pattern
    // -----------------------------------------------------------------------

    /// Return all objects matching a pattern.
    ///
    /// Similar to `match/2` but returns full objects (`'$_'`) instead of
    /// variable bindings.
    ///
    /// OTP source: `erl_db.c::ets_match_object_2`.
    ///
    /// # Errors
    ///
    /// See [`Self::select`], which this delegates to after lifting `pattern`
    /// into a match spec.
    pub fn match_object(
        &self,
        tid: &Term,
        caller: &DreamPid,
        pattern: &Term,
    ) -> Result<Term, EtsError> {
        // Build a match spec: [{pattern, [], '$_'}]
        let spec_term = build_dollar_underscore_spec(pattern);
        self.select(tid, caller, &spec_term)
    }

    // -----------------------------------------------------------------------
    // ets:match/3 -- paginated pattern match (binding lists)
    // -----------------------------------------------------------------------

    /// Run a match pattern over the table with a result `Limit`, returning a
    /// page of at most `Limit` binding lists plus a continuation, or
    /// `'$end_of_table'`.
    ///
    /// `ets:match/3` is `ets:select/3` with the binding-list result body
    /// (`'$$'`): the head pattern is lifted into a `[{Pattern, [], '$$'}]`
    /// match spec and run through the same batched [`EtsRegistry::select3`]
    /// continuation machinery. The continuation round-trips back through
    /// [`EtsRegistry::match_continue`] (which shares the `select/1` decoder),
    /// so multi-page resume is identical to `select/3`.
    ///
    /// OTP source: `lib/stdlib/src/ets.erl::match/3` (line 1397): delegates to
    /// `ets:select/3` with the `[{Pattern,[],['$$']}]` spec built by
    /// `ms_from_pattern('$$', Pattern)`.
    ///
    /// # Errors
    ///
    /// See [`Self::select3`], which this delegates to after lifting `pattern`
    /// into a match spec.
    pub fn match3(
        &self,
        tid: &Term,
        caller: &DreamPid,
        pattern: &Term,
        limit: &Term,
    ) -> Result<Term, EtsError> {
        let spec_term = build_dollar_dollar_spec(pattern);
        self.select3(tid, caller, &spec_term, limit)
    }

    /// Resume a paginated `ets:match/3` traversal from a continuation.
    ///
    /// DREAM `match/3` continuations are ordinary `select/3` continuations
    /// (the `match/3` -> `select/3` lift means the cursor state is identical),
    /// so this shares the [`EtsRegistry::select_continue`] decoder.
    ///
    /// OTP source: `lib/stdlib/src/ets.erl::match/1` (line 1389): delegates to
    /// `ets:select/1` (`select_continue`).
    ///
    /// # Errors
    ///
    /// See [`Self::select_continue`], which this delegates to.
    pub fn match_continue(&self, cont: &Term) -> Result<Term, EtsError> {
        self.select_continue(cont)
    }

    // -----------------------------------------------------------------------
    // ets:match_object/3 -- paginated pattern match (full objects)
    // -----------------------------------------------------------------------

    /// Run a match pattern over the table with a result `Limit`, returning a
    /// page of at most `Limit` full objects plus a continuation, or
    /// `'$end_of_table'`.
    ///
    /// `ets:match_object/3` is `ets:select/3` with the whole-object result
    /// body (`'$_'`); identical batching/continuation contract to
    /// [`EtsRegistry::match3`].
    ///
    /// OTP source: `lib/stdlib/src/ets.erl::match_object/3` (line 1448):
    /// delegates to `ets:select/3` with `[{Pattern,[],['$_']}]`.
    ///
    /// # Errors
    ///
    /// See [`Self::select3`], which this delegates to after lifting `pattern`
    /// into a match spec.
    pub fn match_object3(
        &self,
        tid: &Term,
        caller: &DreamPid,
        pattern: &Term,
        limit: &Term,
    ) -> Result<Term, EtsError> {
        let spec_term = build_dollar_underscore_spec(pattern);
        self.select3(tid, caller, &spec_term, limit)
    }

    /// Resume a paginated `ets:match_object/3` traversal from a continuation.
    ///
    /// Shares the `select/1` decoder, like [`EtsRegistry::match_continue`].
    ///
    /// OTP source: `lib/stdlib/src/ets.erl::match_object/1` (line 1440):
    /// delegates to `ets:select/1`.
    ///
    /// # Errors
    ///
    /// See [`Self::select_continue`], which this delegates to.
    pub fn match_object_continue(&self, cont: &Term) -> Result<Term, EtsError> {
        self.select_continue(cont)
    }

    // -----------------------------------------------------------------------
    // ets:lookup_element/4 -- element extraction with default
    // -----------------------------------------------------------------------

    /// Return the `pos`-th element of the first object matching `key`, or
    /// `default` if no object matches the key.
    ///
    /// Introduced in OTP 26.  Raises `error:badarg` if `pos` is out of range
    /// (i.e. the matched object is shorter than `pos`), but returns `default`
    /// on a missing key.
    ///
    /// OTP source: `erts/emulator/beam/erl_db.c::ets_lookup_element_4`
    /// (lines 2972-3000).  The key difference from `lookup_element/3`: a
    /// missing key returns `BIF_ARG_4` rather than raising `badarg`.
    ///
    /// # Errors
    ///
    /// Returns [`EtsError::NoSuchTable`] if `tid` does not resolve,
    /// [`EtsError::AccessDenied`] if `caller` lacks read access, or
    /// [`EtsError::ElementNotFound`] if `pos` is `0` or past the arity of a
    /// matching object.
    pub fn lookup_element_default(
        &self,
        tid: &Term,
        caller: &DreamPid,
        key: Term,
        pos: usize,
        default: Term,
    ) -> Result<Term, EtsError> {
        let arc = self.resolve(tid)?;
        let t = &*arc;
        t.check_read(caller)?;
        // OTP lookup_element/4 distinguishes a missing key from an invalid
        // position. Keep that distinction inside one keyed storage read.
        Ok(t.lookup_element_if_present(&key, pos)?.unwrap_or(default))
    }

    // -----------------------------------------------------------------------
    // ets:update_element/3
    // -----------------------------------------------------------------------

    /// Atomically update one or more element positions of the object matching
    /// `key` in a `set` or `ordered_set` table.
    ///
    /// `pos_val` is either a single `{Pos, Value}` tuple or a list of such
    /// tuples.  Returns atom `true` if the key exists and all updates were
    /// applied, or atom `false` if the key was not found.
    ///
    /// Raises `error:badarg` if:
    /// - The table is a `bag` or `duplicate_bag`.
    /// - Any position is out of range or equals the key position.
    /// - `pos_val` is not a tuple or list of tuples.
    ///
    /// OTP source: `erts/emulator/beam/erl_db.c::ets_update_element_3` and
    /// `do_update_element` (lines 1371-1460).
    ///
    /// # Errors
    ///
    /// Returns [`EtsError::BadArg`] if `pos_val` is not a `{Pos, Value}`
    /// tuple or list of such tuples, or the table is a `bag`/`duplicate_bag`,
    /// [`EtsError::KeyPos`] if a position equals the table's `keypos`,
    /// [`EtsError::BadPosition`] if a position is out of range,
    /// [`EtsError::NoSuchTable`] if `tid` does not resolve, or
    /// [`EtsError::AccessDenied`] if `caller` lacks write access.
    pub fn update_element(
        &self,
        tid: &Term,
        caller: &DreamPid,
        key: Term,
        pos_val: &Term,
    ) -> Result<Term, EtsError> {
        let updates = parse_pos_val_list(pos_val)?;
        let arc = self.resolve(tid)?;
        let t = &*arc;
        t.check_write(caller)?;
        match t.update_element(&key, &updates)? {
            true => Ok(atom_term("true")),
            false => Ok(atom_term("false")),
        }
    }

    /// `ets:update_element/4` -- like `/3`, but when the key is absent the
    /// `default` tuple is validated and updated with its key element overridden
    /// by the lookup `key`, then the final row is inserted atomically, always
    /// returning atom `true`.
    ///
    /// Raises `error:badarg` if the table is a `bag`/`duplicate_bag`, any
    /// position is out of range or equals the key position, the default is not
    /// a tuple, or the default tuple is too short to hold the key position.
    ///
    /// OTP source: `erts/emulator/beam/erl_db.c::ets_update_element_4` ->
    /// `do_update_element`. The default object is inserted with its key element
    /// overridden by the lookup key (the default tuple's own key value is
    /// irrelevant), matching `update_counter/4`. Verified against OTP 29.0.5:
    ///   ets:update_element(T, k, {2,a}, {other,x,y,z}) -> true, tab=[{k,a,y,z}]
    ///
    /// # Errors
    ///
    /// Returns [`EtsError::BadArg`] if `pos_val` is not a `{Pos, Value}`
    /// tuple or list of such tuples, the table is a `bag`/`duplicate_bag`,
    /// `default` is not a tuple, or `default` is shorter than the table's
    /// `keypos`; [`EtsError::KeyPos`] if a position equals `keypos`;
    /// [`EtsError::BadPosition`] if a position is out of range;
    /// [`EtsError::NoSuchTable`] if `tid` does not resolve; or
    /// [`EtsError::AccessDenied`] if `caller` lacks write access.
    pub fn update_element_default(
        &self,
        tid: &Term,
        caller: &DreamPid,
        key: Term,
        pos_val: &Term,
        default: Term,
    ) -> Result<Term, EtsError> {
        let updates = parse_pos_val_list(pos_val)?;
        let arc = self.resolve(tid)?;
        let t = &*arc;
        t.check_write(caller)?;
        // OTP validates the default tuple even when the key is already present.
        let keyed_default = default_with_key(&default, key.clone(), t.options.keypos)?;
        match t.update_element_with_default(&key, &updates, keyed_default)? {
            true => Ok(atom_term("true")),
            false => Ok(atom_term("false")),
        }
    }

    // -----------------------------------------------------------------------
    // ets:update_counter/3 and ets:update_counter/4
    // -----------------------------------------------------------------------

    /// Atomically increment/decrement one or more integer counter fields of
    /// the object matching `key`.
    ///
    /// `upop` may be:
    /// - A plain integer `Incr` -- increment field at `keypos + 1`.
    /// - A `{Pos, Incr}` tuple.
    /// - A `{Pos, Incr, Threshold, WarpTo}` tuple.
    /// - A list of the above tuple forms.
    ///
    /// Returns the new counter value (integer) when a single op is supplied,
    /// or a list of new values when a list of ops is supplied.
    ///
    /// If `default_obj` is `Some(obj)`, it is inserted when the key is absent
    /// (the `/4` form).  When `default_obj` is `None` and the key is absent,
    /// raises `error:badarg`.
    ///
    /// OTP source: `erts/emulator/beam/erl_db.c::ets_update_counter_3`,
    /// `ets_update_counter_4`, and `do_update_counter` (lines 1494-1680).
    ///
    /// # Errors
    ///
    /// Returns [`EtsError::WrongTableType`] if the table is a
    /// `bag`/`duplicate_bag`; [`EtsError::BadArg`] if `upop` is not an
    /// integer, a counter-op tuple, or a list of such tuples, or if
    /// `default_obj` is not a tuple or is shorter than the table's `keypos`;
    /// [`EtsError::KeyPos`] if an op's position equals `keypos`;
    /// [`EtsError::BadPosition`] if an op's position is out of range;
    /// [`EtsError::BadKey`] if the key is absent and `default_obj` is `None`;
    /// [`EtsError::NoSuchTable`] if `tid` does not resolve; or
    /// [`EtsError::AccessDenied`] if `caller` lacks write access.
    ///
    /// # Panics
    ///
    /// Panics if the counter update reports success (`Some(vals)`) with an
    /// empty `vals` while a single (non-list) `upop` was supplied. This is an
    /// internal invariant: `parse_counter_ops` always produces exactly one
    /// `CounterOp` for a non-list `upop`, and the table's update path returns
    /// one value per op.
    pub fn update_counter(
        &self,
        tid: &Term,
        caller: &DreamPid,
        key: Term,
        upop: &Term,
        default_obj: Option<Term>,
    ) -> Result<Term, EtsError> {
        let arc = self.resolve(tid)?;
        let t = &*arc;
        t.check_write(caller)?;
        let keypos = t.options.keypos;

        // OTP validates a supplied default before entering the update path,
        // even when the key is already present.
        // Source: ets_update_counter_4 -> do_update_counter ->
        // db_lookup_dbterm_hash (erl_db_hash.c): when the key is absent the
        // default object is inserted with `htop[keypos] = key`, i.e. OTP
        // OVERRIDES the default object's key element with the lookup Key. The
        // default tuple's own key-element value is irrelevant. If the default
        // tuple is shorter than keypos (cannot hold the key) it is badarg.
        // Verified against OTP 29.0.5:
        //   ets:update_counter(T, k, {2,1}, {other,0}) -> 1, tab=[{k,1}]
        let keyed_default = default_obj
            .as_ref()
            .map(|default| default_with_key(default, key.clone(), t.options.keypos))
            .transpose()?;
        let (ops, returns_list) = parse_counter_ops(upop, keypos)?;
        let result = match keyed_default {
            Some(default) => Some(t.update_counter_with_default(&key, &ops, default)?),
            None => t.update_counter(&key, &ops)?,
        };

        match result {
            // OTP: key not found -> badarg with cause `badkey`
            // (erl_db.c `do_update_counter`, `EXI_BAD_KEY`).
            None => Err(EtsError::BadKey),
            Some(vals) => {
                if returns_list {
                    Ok(vec_to_list(vals))
                } else {
                    // Single result.
                    Ok(vals.into_iter().next().unwrap())
                }
            }
        }
    }

    // -----------------------------------------------------------------------
    // ets:foldl/3
    // -----------------------------------------------------------------------

    /// Fold over all objects in the table left-to-right, calling `fun_term`
    /// with `(Object, Acc)` for each object.
    ///
    /// Traversal order: unspecified for hash-backed tables; ascending key
    /// order for `ordered_set`.
    ///
    /// `proc` is the calling process handle, used to invoke the fun via
    /// `BifProcess::apply_fun`.  The process handle is passed by mutable
    /// reference because applying a fun may modify process state (e.g.
    /// reduction counter, exception slot).
    ///
    /// OTP source: `lib/stdlib/src/ets.erl::foldl/3` (lines 2487-2508).
    /// OTP's `foldl` iterates via `ets:first/1` + `ets:next_lookup/2`;
    /// concurrent modification of the table during a traversal is
    /// explicitly unspecified (`erts/emulator/beam/erl_db.c` `ets_foldl` +
    /// `safe_fixtable` docs), so DREAM snapshots all objects up front
    /// (releasing the registry/table borrow) and then folds the owned Vec.
    /// That snapshot is what lets the fold fun re-enter the dispatch loop
    /// with the full `ProcessBifCtx` -- it can call other ETS ops, `send`,
    /// `self`, etc. without aliasing the table borrow.
    ///
    /// # Errors
    ///
    /// See [`Self::snapshot_foldl`]: returns [`EtsError::NoSuchTable`] if
    /// `tid` does not resolve, or [`EtsError::AccessDenied`] if `caller`
    /// lacks read access.
    pub fn foldl<P: BifProcess + ?Sized>(
        &self,
        proc: &mut P,
        ctx: Option<&mut P::Ctx<'_>>,
        tid: &Term,
        caller: &DreamPid,
        fun_term: &Term,
        initial_acc: Term,
    ) -> Result<NativeOutcome, EtsError> {
        let objects = self.snapshot_foldl(tid, caller)?;
        fold_objects(proc, ctx, fun_term, initial_acc, objects, EtsFoldKind::Left)
    }

    // -----------------------------------------------------------------------
    // ets:foldr/3
    // -----------------------------------------------------------------------

    /// Fold over all objects in the table right-to-left, calling `fun_term`
    /// with `(Object, Acc)` for each object.
    ///
    /// Traversal order: reverse of `foldl`.  For `ordered_set` this is
    /// descending key order.
    ///
    /// OTP source: `lib/stdlib/src/ets.erl::foldr/3` (lines 2529-2550).
    /// As with `foldl`, the table is snapshotted up front (concurrent
    /// modification during traversal is unspecified per OTP), so the fold
    /// fun can re-enter the dispatch loop with the full `ProcessBifCtx`.
    ///
    /// # Errors
    ///
    /// See [`Self::snapshot_foldr`]: returns [`EtsError::NoSuchTable`] if
    /// `tid` does not resolve, or [`EtsError::AccessDenied`] if `caller`
    /// lacks read access.
    pub fn foldr<P: BifProcess + ?Sized>(
        &self,
        proc: &mut P,
        ctx: Option<&mut P::Ctx<'_>>,
        tid: &Term,
        caller: &DreamPid,
        fun_term: &Term,
        initial_acc: Term,
    ) -> Result<NativeOutcome, EtsError> {
        let objects = self.snapshot_foldr(tid, caller)?;
        fold_objects(
            proc,
            ctx,
            fun_term,
            initial_acc,
            objects,
            EtsFoldKind::Right,
        )
    }

    /// Snapshot the table's objects in `foldl` (forward) iteration order.
    ///
    /// Performs the read-access check, then collects every object into an
    /// owned `Vec<Term>` and releases the table borrow. Separated from the
    /// fold loop so the caller can drop the `&EtsRegistry` borrow before
    /// invoking the fold fun (which may re-enter and touch ETS again).
    ///
    /// # Errors
    ///
    /// Returns [`EtsError::NoSuchTable`] if `tid` does not resolve, or
    /// [`EtsError::AccessDenied`] if `caller` lacks read access.
    pub fn snapshot_foldl(&self, tid: &Term, caller: &DreamPid) -> Result<Vec<Term>, EtsError> {
        let arc = self.resolve(tid)?;
        let t = &*arc;
        t.check_read(caller)?;
        Ok(t.all_objects_foldl())
    }

    /// Snapshot the table's objects in `foldr` (reverse) iteration order.
    ///
    /// See [`EtsRegistry::snapshot_foldl`].
    ///
    /// # Errors
    ///
    /// Returns [`EtsError::NoSuchTable`] if `tid` does not resolve, or
    /// [`EtsError::AccessDenied`] if `caller` lacks read access.
    pub fn snapshot_foldr(&self, tid: &Term, caller: &DreamPid) -> Result<Vec<Term>, EtsError> {
        let arc = self.resolve(tid)?;
        let t = &*arc;
        t.check_read(caller)?;
        Ok(t.all_objects_foldr())
    }

    // -----------------------------------------------------------------------
    // Owner-exit hook construction
    // -----------------------------------------------------------------------

    // -----------------------------------------------------------------------
    // ets:select_count/2 -- count objects matching a match-spec
    // -----------------------------------------------------------------------

    /// Count the number of objects in a table that satisfy a match-spec.
    ///
    /// The match-spec body must evaluate to the atom `true` for each object
    /// to be counted, matching OTP's `select_count` contract.
    ///
    /// Returns an integer `Term`.
    ///
    /// OTP source: `erts/emulator/beam/erl_db.c::ets_select_count_2`
    /// (line 4096); per-backend `db_select_count` in `erl_db_hash.c` and
    /// `erl_db_tree.c`.  The body-must-be-`true` rule mirrors
    /// `select_delete` (`erl_db_hash.c::select_count_on_match_res`,
    /// line 2700: `if (match_res != am_true) return 0;`).
    ///
    /// # Errors
    ///
    /// Returns [`EtsError::BadArg`] if `spec_term` is malformed,
    /// [`EtsError::SystemLimit`] if compilation crosses the recursion bound,
    /// [`EtsError::NoSuchTable`] if `tid` does not resolve, or
    /// [`EtsError::AccessDenied`] if `caller` lacks read access.
    pub fn select_count(
        &self,
        tid: &Term,
        caller: &DreamPid,
        spec_term: &Term,
    ) -> Result<Term, EtsError> {
        let arc = self.resolve(tid)?;
        let t = &*arc;
        t.check_read(caller)?;
        let ms = compile_match_spec_cached(spec_term).map_err(EtsError::from)?;
        let env = MatchEnv::for_caller(pid_term(self.local_pid(caller)?));
        // Keyed fast paths (see `select`): ordered_set RANGE, then bound KEY,
        // then full scan -- count over the narrowed candidate set.
        let count = match keyed_candidates(t, &ms) {
            Some(objs) => objs
                .iter()
                .filter(|obj| {
                    ms.run_with_env(obj, &env)
                        .map(|r| atom_name_str(&r) == Some("true"))
                        .unwrap_or(false)
                })
                .count() as i64,
            // `select_count/2` wants a number, not an object graph: the
            // full-scan path copies nothing out of the table at all.
            None => t.count_scan(&ms, &env),
        };
        Ok(Term::int(count))
    }

    // -----------------------------------------------------------------------
    // ets:select_replace/2 -- atomic match-and-replace
    // -----------------------------------------------------------------------

    /// Atomically match each object against `spec_term` and replace it with the
    /// match-spec body's result, returning the integer count of objects
    /// replaced.
    ///
    /// # Semantics (probed live on OTP 29.0.5)
    ///
    /// - The replacement object the body produces MUST keep the key unchanged.
    ///   OTP enforces this *statically* per clause via `db_match_keeps_key`
    ///   (`erl_db_util.c:1422`): the check runs at spec-compile time, so a
    ///   key-changing spec raises `badarg` even against an empty table. DREAM
    ///   mirrors this with a static key-preservation check before any row is
    ///   touched.
    /// - The replacement need NOT have the same arity or shape -- only the key
    ///   element must be unchanged (`{1,a,b}` -> `{1,a}` is legal).
    /// - `bag` tables raise `badarg` (`erl_db.c::ets_select_replace_2` checks
    ///   `DB_BAG` and bails with `EXI_TAB_TYPE`); `set`, `ordered_set`, and
    ///   `duplicate_bag` are supported.
    /// - The whole operation is atomic under the table write lock: on `badarg`
    ///   no object is modified.
    ///
    /// OTP source: `erts/emulator/beam/erl_db.c::ets_select_replace_2`
    /// (line 4185); the key-keeps validation is `db_match_keeps_key`
    /// (`erl_db_util.c:1422`), wired as the per-clause `on_match_validation`
    /// hook in `db_select_replace_hash`/`db_select_replace_tree`.
    ///
    /// # Errors
    ///
    /// Returns [`EtsError::BadArg`] if the table is a `bag`, `spec_term`
    /// would change a clause's key element, or `spec_term` is malformed;
    /// [`EtsError::SystemLimit`] if compilation crosses the recursion bound;
    /// [`EtsError::NoSuchTable`] if `tid` does not resolve; or
    /// [`EtsError::AccessDenied`] if `caller` lacks write access.
    pub fn select_replace(
        &self,
        tid: &Term,
        caller: &DreamPid,
        spec_term: &Term,
    ) -> Result<Term, EtsError> {
        let arc = self.resolve(tid)?;
        let t = &*arc;
        t.check_write(caller)?;
        // OTP rejects `bag` tables outright (duplicate_bag is allowed).
        // Source: ets_select_replace_2 `if (tb->common.status & DB_BAG)`.
        if t.options.table_type == TableType::Bag {
            return Err(EtsError::BadArg);
        }
        // OTP's backend analyzes every clause with `db_match_keeps_key` before
        // it invokes `db_match_compile`. The iterative structural check keeps
        // that precedence without consuming native stack: a key-changing
        // clause is `badarg` even when a later clause crosses DREAM's compiler
        // depth bound.
        let keypos = t.options.keypos;
        if !spec_keeps_key(spec_term, keypos) {
            return Err(EtsError::BadArg);
        }
        let ms = compile_match_spec_cached(spec_term).map_err(EtsError::from)?;
        let env = MatchEnv::for_caller(pid_term(self.local_pid(caller)?));
        let replaced = t.select_replace(&ms, &env, keypos)?;
        Ok(Term::int(replaced))
    }

    // -----------------------------------------------------------------------
    // ets:rename/2 -- rename a named ETS table
    // -----------------------------------------------------------------------

    /// Rename a table's atom name.
    ///
    /// `new_name` must be an atom.  For named tables the old name is removed
    /// from the name index and the new name is inserted; the return value is
    /// the new name atom.  For anonymous (non-named) tables the internal name
    /// field is updated but the name index is unaffected; the return value is
    /// the original table identifier (the tid integer).
    ///
    /// Returns `error:badarg` if `new_name` is not an atom, if the new name is
    /// already in use by another named table, or if the table does not exist.
    ///
    /// OTP source: `erts/emulator/beam/erl_db.c::ets_rename_2` (line 2444).
    /// Key rules (from the source):
    /// - Non-atom `NewName` -> badarg.
    /// - Named table: removes the old name from `meta_name_tab`, inserts the
    ///   new one; returns `NewName`.
    /// - Non-named table: only updates `the_name`; returns the tid (BIF_ARG_1).
    ///
    /// # Errors
    ///
    /// Returns [`EtsError::BadArg`] if `caller` is not local to this
    /// registry's identity domain or `new_name` is not an atom,
    /// [`EtsError::NoSuchTable`] if `tid` does not resolve,
    /// [`EtsError::AccessDenied`] if `caller` does not own the table, or
    /// [`EtsError::AlreadyExists`] if `new_name` is already claimed by a
    /// different named table.
    ///
    /// # Panics
    ///
    /// Panics if the table's `owner` or `name` `RwLock` is poisoned by an
    /// earlier panic elsewhere in the registry.
    pub fn rename(
        &mut self,
        tid: &Term,
        caller: &DreamPid,
        new_name: Term,
    ) -> Result<Term, EtsError> {
        let caller = self.local_pid(caller)?;
        // OTP: non-atom NewName -> badarg regardless of table validity.
        let new_name_str = atom_name_str(&new_name).ok_or(EtsError::BadArg)?;

        let arc = self.resolve(tid)?;

        // Only the owner may rename (write access required).
        if *arc.owner.read().unwrap() != caller {
            return Err(EtsError::AccessDenied);
        }

        // "Named" for index purposes means the table was created with
        // `named_table` -- NOT merely that it carries a `name` term. An
        // unnamed table that has already been renamed once also has
        // `name.is_some()`, but it must keep taking the unnamed branch so a
        // second rename does not register it in the named index.
        let (is_named, old_name_str) = {
            let t = &*arc;
            let named = t.options.named_table;
            let old = t
                .name
                .read()
                .unwrap()
                .as_ref()
                .and_then(|name| atom_name_str(name.as_term()).map(str::to_owned));
            (named, old)
        };

        if is_named {
            // New name must not already be claimed by a different table.
            if let Some(existing_id) = self.named.get(new_name_str).copied() {
                // Allow rename to the same name (idempotent).
                let self_id = TableId(arc.id);
                if existing_id != self_id {
                    return Err(EtsError::AlreadyExists);
                }
            }

            // Remove old name entry.
            if let Some(old) = &old_name_str {
                self.named.remove(old);
            }
            // Insert new name entry.
            let self_id = TableId(arc.id);
            self.named.insert(new_name_str.to_owned(), self_id);

            // Update the stored name term in the table.
            *arc.name.write().unwrap() = Some(dreamvm_term::OffHeapTerm::detach(&new_name));

            Ok(new_name)
        } else {
            // Non-named table: just update internal name field; return tid.
            *arc.name.write().unwrap() = Some(dreamvm_term::OffHeapTerm::detach(&new_name));
            Ok(tid.clone())
        }
    }

    // -----------------------------------------------------------------------
    // ets:take/2 -- atomically remove and return objects matching a key
    // -----------------------------------------------------------------------

    /// Remove all objects matching `key` and return them as a BEAM list.
    ///
    /// Equivalent to `ets:lookup(Tab, Key)` followed by `ets:delete(Tab, Key)`,
    /// but atomic.  Returns an empty list when the key is not present.
    ///
    /// OTP source: `erts/emulator/beam/erl_db.c::ets_take_2` (line 1355);
    /// per-backend `db_take` in `erl_db_hash.c` / `erl_db_tree.c`.
    ///
    /// # Errors
    ///
    /// Returns [`EtsError::NoSuchTable`] if `tid` does not resolve, or
    /// [`EtsError::AccessDenied`] if `caller` lacks write access.
    pub fn take(&self, tid: &Term, caller: &DreamPid, key: Term) -> Result<Term, EtsError> {
        let arc = self.resolve(tid)?;
        let t = &*arc;
        t.check_write(caller)?;
        Ok(vec_to_list(t.take(&key)))
    }

    // -----------------------------------------------------------------------
    // ets:safe_fixtable/2 -- fix/unfix a table for traversal
    // -----------------------------------------------------------------------

    /// Fix or unfix a table for safe traversal.
    ///
    /// Fixation is what makes a stepwise `first` / `next` walk of a hash-backed
    /// table safe against concurrent deletion, per `lib/stdlib/src/ets.erl`'s
    /// "safe traversal" contract: while a table is fixed, an erase leaves its
    /// slot in place so no live key moves and the erased key stays usable as a
    /// `next/2` anchor (see `Table::hash_tombstones_deletes`). The `select` /
    /// `match` / `foldl` family snapshots up front and is already stable
    /// without it, and `ordered_set` is safe by definition.
    ///
    /// This also tracks each process's logical fix count and the first-fix
    /// timestamps, because `ets:info/2` exposes that state. It returns `true`
    /// on success.
    ///
    /// OTP source: `erts/emulator/beam/erl_db.c::ets_safe_fixtable_2`
    /// (line 1136).
    ///
    /// `Fix` must be the atom `true` or `false`; any other value raises
    /// `error:badarg` matching OTP (`ets_safe_fixtable_2` line 1162:
    /// `BIF_ERROR(BIF_P, BADARG)` on the non-boolean branch).
    ///
    /// # Errors
    ///
    /// Returns [`EtsError::BadArg`] if `caller` is not local to this
    /// registry's identity domain or `fix` is not the atom `true`/`false`,
    /// [`EtsError::NoSuchTable`] if `tid` does not resolve, or
    /// [`EtsError::AccessDenied`] if `caller` lacks read access.
    ///
    /// # Panics
    ///
    /// Panics if the fixation index `Mutex` or the table's `fixation` `Mutex`
    /// is poisoned by an earlier panic elsewhere in the registry.
    pub fn safe_fixtable(
        &self,
        tid: &Term,
        caller: &DreamPid,
        fix: &Term,
    ) -> Result<Term, EtsError> {
        let caller = self.local_pid(caller)?;
        // Validate: table must exist and be accessible.
        let arc = self.resolve(tid)?;
        let t = &*arc;
        t.check_read(&caller)?;

        // Validate: Fix must be true or false.
        let do_fix = match atom_name_str(fix) {
            Some("true") => true,
            Some("false") => false,
            _ => return Err(EtsError::BadArg),
        };

        // OTP exposes the fixation state through `ets:info/2`
        // (`fixed`/`safe_fixed`/`safe_fixed_monotonic_time`) and real code reads
        // + pattern-matches those keys, so the logical state is tracked here to
        // keep the introspection contract OTP-identical -- and the hash
        // backend's erase discipline reads the same state.
        // Keep the sparse reverse index and the authoritative per-table state
        // in one transition. Concurrent fix/unfix calls take these locks in
        // this order; registry writers are excluded by the outer shared guard.
        let table_id = TableId(t.id);
        let mut fixed_tables_by_pid = self.fixed_tables_by_pid.lock().unwrap();
        let mut fixation = t.fixation.lock().unwrap();
        if do_fix {
            if fixation.fix(&caller) {
                fixed_tables_by_pid
                    .entry(caller.clone())
                    .or_default()
                    .push(table_id);
            }
        } else if fixation.unfix(&caller) {
            let remove_pid = if let Some(fixed_ids) = fixed_tables_by_pid.get_mut(&caller) {
                fixed_ids.retain(|id| *id != table_id);
                fixed_ids.is_empty()
            } else {
                false
            };
            if remove_pid {
                fixed_tables_by_pid.remove(&caller);
            }
        }
        // Republish the lock-free flag the erase paths read, and compact the
        // tombstones if this released the table's last fix. Done under the
        // fixation guard so the flag cannot disagree with the state.
        t.sync_fixation(&fixation);
        Ok(atom_term("true"))
    }

    // -----------------------------------------------------------------------
    // ets:setopts/2 -- mutate table options post-creation
    // -----------------------------------------------------------------------

    /// Mutate table options after creation.
    ///
    /// Supported options:
    /// - `{heir, none}` -- clear the heir.
    /// - `{heir, Pid}` -- set an heir that receives ownership silently.
    /// - `{heir, Pid, HeirData}` -- set heir with data.
    /// - `{protection, public | protected | private}` -- change access mode.
    ///
    /// `{read_concurrency, bool}` and `{write_concurrency, bool}` are accepted
    /// and stored for `ets:info/2`. Changing them after creation does not
    /// rebuild the table's storage backend.
    ///
    /// `Opts` may be a single option tuple or a list of option tuples.
    /// Returns atom `true` on success.
    ///
    /// OTP source: `erts/emulator/beam/erl_db.c::ets_setopts_2` (line 3146).
    /// Only the table owner may call `setopts/2` (OTP line 3202:
    /// `if (tb->common.owner != BIF_P->common.id) goto badarg`).
    ///
    /// # Errors
    ///
    /// Returns [`EtsError::BadArg`] if `caller` is not local to this
    /// registry's identity domain, `opts_term` is neither an option tuple nor
    /// a list of option tuples, an option tuple has an unrecognised key or
    /// malformed value, or a `{heir, Pid, _}` / `{heir, Pid}` pid is not
    /// local; [`EtsError::NoSuchTable`] if `tid` does not resolve; or
    /// [`EtsError::AccessDenied`] if `caller` does not own the table.
    ///
    /// # Panics
    ///
    /// Panics if the table's `owner` `RwLock` is poisoned by an earlier panic
    /// elsewhere in the registry.
    pub fn setopts(
        &self, // does not modify the directory (tables/named/next_id); only per-table fields
        tid: &Term,
        caller: &DreamPid,
        opts_term: &Term,
    ) -> Result<Term, EtsError> {
        let caller = self.local_pid(caller)?;
        let arc = self.resolve(tid)?;
        // Only the owner may call setopts. The read guard is held for the
        // whole call so a concurrent `give_away` (owner.write()) cannot
        // transfer ownership between this check and the apply below (a
        // former owner would otherwise mutate the new owner's table).
        let owner_guard = arc.owner.read().unwrap();
        if *owner_guard != caller {
            return Err(EtsError::AccessDenied);
        }

        // Normalise: single tuple -> one-element list.
        let opts_list = if matches!(opts_term.view(), ReprView::Tuple(_)) {
            vec![opts_term.clone()]
        } else {
            term_to_list(opts_term).ok_or(EtsError::BadArg)?
        };

        // Parse each option; fail fast on bad input (OTP validates before
        // applying any change -- `setopts` validates all opts first, then
        // applies).
        // OTP's `ets:setopts/2` accepts ONLY `heir` and `protection`
        // (`erl_db.c::ets_setopts_2`, lines 3154-3196: the option switch has
        // exactly `am_heir` and `am_protection` arms; every other key hits
        // `default: goto badarg`). `read_concurrency`, `write_concurrency`,
        // and `decentralized_counters` are creation-only options and raise
        // `badarg` when passed to setopts -- verified live on OTP 29.0.5.
        #[derive(Clone)]
        enum SetOpt {
            HeirNone,
            HeirPid { pid: DreamPid, data: Option<Stored> },
            Protection(AccessMode),
        }

        let mut changes: Vec<SetOpt> = Vec::with_capacity(opts_list.len());
        for opt in &opts_list {
            match opt.view() {
                ReprView::Tuple(elems) if elems.len() == 2 => {
                    let key = atom_name_str(&elems[0]).ok_or(EtsError::BadArg)?;
                    match key {
                        "heir" => {
                            // {heir, none} or {heir, Pid}
                            match elems[1].view() {
                                ReprView::Atom(a) if a.atom().as_str() == "none" => {
                                    changes.push(SetOpt::HeirNone);
                                }
                                ReprView::Pid(_) => {
                                    // {heir, Pid}: ERTS stores THE_NON_VALUE,
                                    // transferring ownership silently on exit.
                                    if let ReprView::Pid(p) = elems[1].view() {
                                        if p.local_parts(&self.identity_domain).is_none() {
                                            return Err(EtsError::BadArg);
                                        }
                                        changes.push(SetOpt::HeirPid {
                                            pid: p.clone(),
                                            data: None,
                                        });
                                    }
                                }
                                _ => return Err(EtsError::BadArg),
                            }
                        }
                        "protection" => {
                            let mode = match atom_name_str(&elems[1]) {
                                Some("public") => AccessMode::Public,
                                Some("protected") => AccessMode::Protected,
                                Some("private") => AccessMode::Private,
                                _ => return Err(EtsError::BadArg),
                            };
                            changes.push(SetOpt::Protection(mode));
                        }
                        _ => return Err(EtsError::BadArg),
                    }
                }
                ReprView::Tuple(elems) if elems.len() == 3 => {
                    let key = atom_name_str(&elems[0]).ok_or(EtsError::BadArg)?;
                    if key == "heir" {
                        if let ReprView::Pid(p) = elems[1].view() {
                            if p.local_parts(&self.identity_domain).is_none() {
                                return Err(EtsError::BadArg);
                            }
                            // Detach off-heap: the heir data is retained in the
                            // table config (independent of every process's GC) and
                            // read into the `{'ETS-TRANSFER', ...}` message on owner
                            // exit. A sharing `clone` under the C4 flip would leave
                            // it pointing into the setting process's young arena,
                            // dangling after that process GCs (the same write-side
                            // UAF as the ETS object writers).
                            let data = Stored::detach(&elems[2]);
                            changes.push(SetOpt::HeirPid {
                                pid: p.clone(),
                                data: Some(data),
                            });
                        } else {
                            return Err(EtsError::BadArg);
                        }
                    } else {
                        return Err(EtsError::BadArg);
                    }
                }
                _ => return Err(EtsError::BadArg),
            }
        }

        // Apply validated changes to the live interior-mutable cells. The
        // heir list is written under the `heir` RwLock; `protection` is an
        // atomic store into `access`.
        for change in changes {
            match change {
                SetOpt::HeirNone => {
                    *arc.heir.write().unwrap() = HeirConfig::None;
                }
                SetOpt::HeirPid { pid, data } => {
                    *arc.heir.write().unwrap() = HeirConfig::Pid { pid, data };
                }
                SetOpt::Protection(mode) => {
                    arc.access
                        .store(mode.to_u8(), std::sync::atomic::Ordering::Release);
                }
            }
        }
        Ok(atom_term("true"))
    }

    // -----------------------------------------------------------------------
    // ets:match_spec_compile/1 -- compile a match-spec into an opaque form
    // -----------------------------------------------------------------------

    /// Compile a match specification into a compiled form that can be passed
    /// to `match_spec_run/2`.
    ///
    /// Returns an opaque Erlang magic reference (`is_reference/1` is `true`)
    /// carrying a validated off-heap source graph. The graph is released with
    /// the final payload-bearing term. A weak registry entry permits
    /// same-session ETF round trips to reattach while the source remains live.
    /// `MatchSpec` contains scheduler-local `Term` values, so `match_spec_run/2`
    /// rebuilds that IR on the executing scheduler rather than putting it in
    /// the cross-scheduler magic payload.
    ///
    /// N5 (ADR 0013 section 3): the handle is now an opaque reference rather
    /// than the structurally-inspectable `{'$dream_ms', Spec}` wrapper, so a
    /// user cannot forge or inspect it -- exactly OTP's contract.  This also
    /// closes the `dets` continuation cosmetic gap (a chunked continuation now
    /// carries `{match_spec, #Ref<>}` like OTP, not the wrapper).
    ///
    /// OTP source: `lib/stdlib/src/ets.erl::match_spec_compile/1` (line 1185);
    /// the actual compilation is in `erts/emulator/beam/erl_db_util.c::db_match_compile`.
    /// OTP itself states "the compiled form is only valid in the current
    /// session" (docs).
    ///
    /// # Errors
    ///
    /// Returns [`EtsError::BadArg`] if `spec_term` is malformed (see
    /// [`compile_match_spec`]), or [`EtsError::SystemLimit`] if compilation
    /// crosses the recursion bound.
    ///
    /// # Panics
    ///
    /// Panics if this VM identity domain rejects the freshly-minted magic
    /// reference's counter words (an internal invariant -- the words are
    /// generated by this same domain's counter, so they are always valid for
    /// it), or if the compiled-match-spec index `Mutex` is poisoned by an
    /// earlier panic elsewhere in the registry.
    pub fn match_spec_compile(&mut self, spec_term: &Term) -> Result<Term, EtsError> {
        let source = dreamvm_term::OffHeapTerm::detach(spec_term);
        compile_match_spec(source.as_term()).map_err(EtsError::from)?;
        let reference = self
            .identity_domain
            .mint_magic_ref(magic_ref_counter_words(next_ref_counter()))
            .expect("match-spec magic reference inputs are valid");
        let compiled = Arc::new(CompiledMatchSpec {
            source,
            reference: reference.clone(),
            index: Arc::downgrade(&self.compiled_ms),
        });
        self.compiled_ms
            .lock()
            .expect("compiled match-spec index poisoned")
            .insert(reference.clone(), Arc::downgrade(&compiled));
        Ok(Term::magic_reference(
            reference,
            MagicPayload::new(compiled),
        ))
    }

    // -----------------------------------------------------------------------
    // ets:is_compiled_ms/1 -- test whether a term is a compiled match-spec
    // -----------------------------------------------------------------------

    /// Test whether `term` is the result of a previous `match_spec_compile/1`
    /// call.  Returns `true` for a genuine compiled match-spec and `false` for
    /// anything else -- in particular, a *raw* (uncompiled) match-spec list
    /// returns `false`.  Never raises: every term is either a compiled MS or
    /// it is not.
    ///
    /// OTP source: `erts/emulator/beam/erl_db.c::ets_is_compiled_ms_1` returns
    /// `true` iff the argument is an internal magic ref whose magic binary is a
    /// compiled match-prog (`erts_db_get_match_prog_binary`).  A user cannot
    /// forge a magic ref, so in C BEAM the embedded program is always valid by
    /// construction.
    ///
    /// DREAM's compiled MS is an opaque magic reference carrying a typed
    /// program. A payload-less reference is recognized only when its identity
    /// still resolves through the weak same-VM reattachment index.
    pub fn is_compiled_ms(&self, term: &Term) -> bool {
        self.compiled_ms_program(term).is_some()
    }

    /// Resolve a compiled-MS handle to its retained source.
    ///
    /// Live magic refs use their in-term payload directly. A payload-less
    /// reference produced by an ETF round trip can reattach only while another
    /// live magic ref retains the program.
    fn compiled_ms_program(&self, term: &Term) -> Option<Arc<CompiledMatchSpec>> {
        if let Some(program) = term
            .magic_payload()
            .and_then(|payload| payload.downcast_arc::<CompiledMatchSpec>())
        {
            return Some(program);
        }
        let ReprView::Ref(r) = term.view() else {
            return None;
        };
        r.local_parts(&self.identity_domain)?;
        self.compiled_ms
            .lock()
            .expect("compiled match-spec index poisoned")
            .get(r)?
            .upgrade()
    }

    // -----------------------------------------------------------------------
    // ets:match_spec_run_r/3 -- run a compiled match-spec against a list
    // -----------------------------------------------------------------------

    fn match_spec_results(
        &self,
        list_term: &Term,
        caller: &DreamPid,
        compiled_ms: &Term,
    ) -> Result<Vec<Term>, EtsError> {
        let ms = self
            .compiled_ms_program(compiled_ms)
            .ok_or(EtsError::BadArg)?;
        let ms = compile_match_spec(ms.source.as_term()).map_err(EtsError::from)?;
        let items = term_to_list(list_term).ok_or(EtsError::BadArg)?;
        let env = MatchEnv::for_caller(pid_term(self.local_pid(caller)?));
        Ok(items
            .iter()
            .filter_map(|item| ms.run_with_env(item, &env))
            .collect())
    }

    /// Apply a compiled match-spec to each element of `list`, collecting the
    /// result for each matching element.
    ///
    /// `compiled_ms` must be the result of a previous `match_spec_compile/1`
    /// call.  Raises `error:badarg` if `compiled_ms` is not a valid compiled
    /// form or if `list` is not a proper list.
    ///
    /// `caller` supplies the process context for `self/0` and `node/0`,
    /// matching OTP's `match_spec_run/2` execution in the calling process.
    ///
    /// OTP source: `lib/stdlib/src/ets.erl::match_spec_run/2` (line 2296):
    /// `match_spec_run(List, CompiledMS) -> lists:reverse(match_spec_run_r(List, CompiledMS, []))`.
    /// `match_spec_run_r/3` is a BIF (`erts/emulator/beam/erl_db_util.c`);
    /// DREAM re-uses the existing match-spec engine with caller context.
    ///
    /// # Errors
    ///
    /// Returns [`EtsError::BadArg`] if `compiled_ms` is not a live
    /// compiled-match-spec handle, its retained source is invalid, `list_term`
    /// is not a proper list, or `caller` is not local to this registry's
    /// identity domain. Returns [`EtsError::SystemLimit`] if recompiling the
    /// retained source crosses the native-stack safety bound.
    pub fn match_spec_run(
        &self,
        list_term: &Term,
        caller: &DreamPid,
        compiled_ms: &Term,
    ) -> Result<Term, EtsError> {
        Ok(vec_to_list(self.match_spec_results(
            list_term,
            caller,
            compiled_ms,
        )?))
    }

    /// Apply a compiled match-spec and prepend each result to `accumulator`.
    ///
    /// This is the native contract behind OTP's `ets:match_spec_run_r/3` BIF.
    /// Results are accumulated in reverse input order. The accumulator is an
    /// arbitrary term, so an empty input returns it unchanged and a non-list
    /// accumulator becomes the tail of an improper result list.
    ///
    /// # Errors
    ///
    /// See [`Self::match_spec_run`]: returns [`EtsError::BadArg`] for an
    /// invalid handle, source, list, or caller, and [`EtsError::SystemLimit`]
    /// if recompiling the retained source crosses the native-stack safety
    /// bound.
    pub fn match_spec_run_r(
        &self,
        list_term: &Term,
        caller: &DreamPid,
        compiled_ms: &Term,
        accumulator: &Term,
    ) -> Result<Term, EtsError> {
        let mut result = accumulator.clone();
        for item in self.match_spec_results(list_term, caller, compiled_ms)? {
            result = Term::cons(item, result);
        }
        Ok(result)
    }

    // -----------------------------------------------------------------------
    // ets:repair_continuation/2 -- restore a select continuation
    // -----------------------------------------------------------------------

    /// Restore an opaque `select/3` continuation after it has been serialised
    /// through external term format (sent between nodes or stored on disk).
    ///
    /// DREAM's continuations are pure Erlang terms (a 3-tuple with a tag atom,
    /// remaining-results list, and limit integer) and survive serialisation
    /// intact.  There is no compiled match-spec reference embedded in them
    /// (unlike OTP's continuations, which do embed an `MSRef`).  This BIF is
    /// therefore a near-no-op: it validates the inputs and returns the
    /// continuation unchanged (logging the call at `trace` level for
    /// diagnostics during integration testing).
    ///
    /// Returns `'$end_of_table'` unchanged when the continuation is exhausted.
    ///
    /// `ms` may be EITHER a raw (uncompiled) match-spec list OR a compiled-MS
    /// reference from `ets:match_spec_compile/1`. OTP accepts both forms as the
    /// second argument (verified live on OTP 29.0.5); a compiled-MS ref is an
    /// opaque handle, NOT a compilable spec term, so it must be recognised
    /// directly rather than passed through `compile_match_spec` (which would
    /// reject the ref as malformed).
    ///
    /// Raises `error:badarg` if:
    /// - `ms` is neither a compiled-MS ref nor a valid compilable match-spec.
    /// - `cont` is neither a valid DREAM continuation nor `'$end_of_table'`.
    ///
    /// OTP source: `lib/stdlib/src/ets.erl::repair_continuation/2` (line 2348).
    ///
    /// # Errors
    ///
    /// Returns [`EtsError::BadArg`] if `ms` is neither a live compiled-MS
    /// reference nor a valid match spec, or if `cont` is neither
    /// `'$end_of_table'` nor a well-formed DREAM continuation. Returns
    /// [`EtsError::SystemLimit`] if raw match-spec compilation crosses the
    /// recursion bound.
    pub fn repair_continuation(&self, cont: &Term, ms: &Term) -> Result<Term, EtsError> {
        // Validate the match-spec. A compiled-MS ref (`match_spec_compile/1`
        // result) is an opaque handle and is accepted as-is; only a raw spec
        // list is run through `compile_match_spec` to reject malformed input.
        if !self.is_compiled_ms(ms) {
            compile_match_spec(ms).map_err(EtsError::from)?;
        }

        // '$end_of_table' is a valid exhausted continuation; pass through.
        if atom_name_str(cont) == Some("$end_of_table") {
            return Ok(cont.clone());
        }

        // Validate that `cont` is a well-formed DREAM continuation.
        // decode_continuation returns None on malformed input.
        if decode_continuation(cont).is_none() {
            return Err(EtsError::BadArg);
        }

        // DREAM continuations are pure terms -- no embedded match-spec
        // reference to re-establish.  Return cont unchanged.
        tracing::trace!(
            target: "dreamvm_ets::repair_continuation",
            "repair_continuation called; DREAM continuations are term-safe, returning unchanged"
        );
        Ok(cont.clone())
    }

    // -----------------------------------------------------------------------
    // Owner-exit hook construction
    // -----------------------------------------------------------------------

    /// Build an `EtsOwnerExitHook` for the given owner.
    ///
    /// The hook is passed to the process scheduler and called when `owner`
    /// exits.
    ///
    /// # Errors
    ///
    /// Returns [`EtsError::BadArg`] if `owner` is not local to this
    /// registry's identity domain.
    pub fn make_owner_exit_hook(&self, owner: DreamPid) -> Result<EtsOwnerExitHook, EtsError> {
        Ok(EtsOwnerExitHook {
            owner: self.local_pid(&owner)?,
        })
    }
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Fold `objects` (already snapshotted in iteration order) calling
/// `fun_term` as `Fun(Object, Acc)` for each, threading the accumulator.
///
/// When running inside a real interpreter, it uses the trap-and-resume path:
/// calls `setup_closure_entry` for the first object and
/// returns `NativeOutcome::ApplyFunCall { cont: EtsFold { ... } }` so the
/// scheduler can park the process and resume after the closure returns.
/// On stub processes (unit tests), `setup_closure_entry` returns `None` and
/// the synchronous loop is used as a fallback.
///
/// The `ctx` carries the real `ProcessBifCtx` so the fold fun can re-enter
/// the dispatch loop and reach process-aware BIFs (`spawn`/`send`/`self`,
/// other ETS ops, `lists:*`/`maps:*`). Shared by `foldl` and `foldr`; the
/// only difference between them is the order `objects` arrives in.
///
/// `kind` is passed through into the continuation for diagnostics and for
/// the resume hook to distinguish left vs right folds.
pub(crate) fn fold_objects<P: BifProcess + ?Sized>(
    proc: &mut P,
    mut ctx: Option<&mut P::Ctx<'_>>,
    fun_term: &Term,
    initial_acc: Term,
    objects: Vec<Term>,
    kind: EtsFoldKind,
) -> Result<NativeOutcome, EtsError> {
    // Empty table: return accumulator immediately.
    if objects.is_empty() {
        return Ok(NativeOutcome::Return(initial_acc));
    }

    // Try the trap+resume path for the first object.
    proc.charge_reductions(1);
    let first_obj = objects[0].clone();
    let first_args = [first_obj, initial_acc.clone()];
    match proc
        .setup_closure_entry(fun_term, &first_args, ctx.as_deref_mut())
        .map_err(|_| EtsError::BadArg)?
    {
        Some(execution) => {
            // Closure is set up; return ApplyFunCall so the dispatcher parks.
            return Ok(NativeOutcome::ApplyFunCall {
                cont: ApplyFunContinuation::EtsFold {
                    objects,
                    next_idx: 1,
                    acc: initial_acc,
                    fun_term: fun_term.clone(),
                    kind,
                },
                execution,
            });
        }
        None => {
            // Synchronous fallback (test doubles and unresolved targets).
        }
    }

    // Synchronous fallback: run the full fold loop.
    let mut acc = initial_acc;
    for obj in objects {
        proc.charge_reductions(1);
        let args = [obj, acc];
        let ctx_ref: Option<&mut P::Ctx<'_>> = ctx.as_deref_mut();
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        let result = proc
            .apply_fun(fun_term, &args, ctx_ref)
            .map_err(|_| EtsError::BadArg)?;
        #[cfg(feature = "term-heap-kernel-migration")]
        let result = {
            let _ = (proc, fun_term, args, ctx_ref);
            unreachable!("selected ETS folds always return an ApplyFunCall continuation")
        };
        if callback_requested_halt(proc, &ctx) {
            return Ok(NativeOutcome::Return(atom_term("ok")));
        }
        acc = result;
    }
    Ok(NativeOutcome::Return(acc))
}

/// Resume hook for `ets:foldl/3` and `ets:foldr/3`.
///
/// Called by the sentinel handler in the interp when the closure returns
/// normally. Threads `closure_result` into the accumulator and either sets up
/// the next closure call (via `proc.setup_closure_entry`) or returns the
/// final accumulator.
///
/// Returns `NativeOutcome::Return(acc)` when all objects are exhausted, or
/// `NativeOutcome::ApplyFunCall { cont, execution }` when there are more
/// objects to fold.
/// If the process adapter cannot enter the closure, the current accumulator is
/// returned. The interpreter adapter handles ordinary local and resolved
/// external funs; lightweight test adapters can use the fallback.
///
/// # Errors
///
/// Propagates whatever [`Exception`](dreamvm_error::Exception)
/// `P::setup_closure_entry` raises when `fun_term` is invalid (`badarity` or
/// `badfun`) for the next `Fun(Object, Acc)` call.
#[allow(clippy::too_many_arguments)]
pub fn resume_ets_fold<P: BifProcess + ?Sized>(
    proc: &mut P,
    ctx: Option<&mut P::Ctx<'_>>,
    objects: Vec<Term>,
    next_idx: usize,
    _prev_acc: Term,
    fun_term: Term,
    kind: EtsFoldKind,
    closure_result: Term,
) -> Result<NativeOutcome, dreamvm_error::Exception> {
    // The closure_result IS the new accumulator (Fun(Obj, Acc) -> NewAcc).
    let new_acc = closure_result;

    if next_idx >= objects.len() {
        // All objects consumed: return final accumulator.
        return Ok(NativeOutcome::Return(new_acc));
    }

    // Set up next closure call.
    proc.charge_reductions(1);
    let next_obj = objects[next_idx].clone();
    let next_args = [next_obj, new_acc.clone()];
    match proc.setup_closure_entry(&fun_term, &next_args, ctx)? {
        Some(execution) => Ok(NativeOutcome::ApplyFunCall {
            cont: ApplyFunContinuation::EtsFold {
                objects,
                next_idx: next_idx + 1,
                acc: new_acc,
                fun_term,
                kind,
            },
            execution,
        }),
        None => {
            // External fun / stub: shouldn't happen in real interp.
            // Return current acc as a safe fallback.
            Ok(NativeOutcome::Return(new_acc))
        }
    }
}

fn end_of_table() -> Term {
    atom_term("$end_of_table")
}

/// Build the `{Key, [Object]}` pair returned by the `*_lookup` iteration
/// family, or `'$end_of_table'` when `key` is `None`.
///
/// The object list is always a proper list -- one element for set/ordered_set,
/// every matching object for bag/duplicate_bag -- matching OTP's
/// `{Key, [Object]}` spec for `first_lookup`/`next_lookup`/`last_lookup`/
/// `prev_lookup` (`ets.erl`).
fn key_lookup_pair(entry: Option<(Term, Vec<Term>)>) -> Term {
    match entry {
        Some((key, objects)) => Term::tuple(vec![key, vec_to_list(objects)]),
        None => end_of_table(),
    }
}

fn bool_term(s: &'static str) -> Term {
    atom_term(s)
}

fn atom_name_str(t: &Term) -> Option<&str> {
    if let ReprView::Atom(a) = t.view() {
        Some(a.atom().as_str())
    } else {
        None
    }
}

/// Build the `{'ETS-TRANSFER', Tid, FromPid, HeirData}` message.
///
/// OTP source: `erl_db.c::send_ets_transfer` -- builds a 4-tuple message
/// and sends it to the heir process.
fn ets_transfer_msg(tid_term: Term, from: DreamPid, data: Term) -> Term {
    let tag = atom_term("ETS-TRANSFER");
    let from_term = pid_term(from);
    Term::tuple(vec![tag, tid_term, from_term, data])
}

/// Internal tag atom for a `select/3` continuation.
///
/// OTP's `select/1` continuation is an opaque term the caller round-trips
/// without inspecting; DREAM encodes it as a 3-tuple tagged with this atom
/// (`{'$dream_ets_cont', RemainingResults, Limit}`). The leading `$` keeps it
/// out of any namespace a user program would construct deliberately.
const SELECT_CONT_TAG: &str = "$dream_ets_cont";

/// Parse the positive small-integer chunk bound used by the select, match, and
/// match-object families.
///
/// Callers invoke this only after table resolution and access validation,
/// matching OTP's `DB_BIF_GET_TABLE` followed by its `chunk_size` check. The
/// saturating conversion keeps this total on narrower Rust targets.
fn positive_select_limit(limit: &Term) -> Result<usize, EtsError> {
    let ReprView::Int(limit) = limit.view() else {
        return Err(EtsError::BadArg);
    };
    if limit < 1 {
        return Err(EtsError::BadArg);
    }
    Ok(usize::try_from(limit).unwrap_or(usize::MAX))
}

/// Split `results` into a batch of at most `limit` items plus a continuation.
///
/// Returns `'$end_of_table'` when `results` is empty (OTP returns
/// `'$end_of_table'` rather than `{[], Cont}` when a `select/3` /`select/1`
/// step yields no matches).
///
/// # Last-page continuation slot (OTP parity)
///
/// OTP collapses the continuation slot to the atom `'$end_of_table'` on the
/// last page: when a page comes up SHORT (fewer than `limit` results, i.e. the
/// scan reached the end within this page), the returned tuple is
/// `{Batch, '$end_of_table'}` rather than `{Batch, Continuation}`. A FULL page
/// (`take == limit`) always carries a real continuation -- even when nothing
/// remains -- because the backend cannot know it is finished until it tries to
/// advance and finds nothing (the next `select/1` then yields
/// `'$end_of_table'`). Probed live on OTP 29.0.5 for both `select/3` and
/// `match/3`:
///
/// - size 5, limit 2: pages `{[..2..],Cont}`, `{[..2..],Cont}`,
///   `{[..1..],'$end_of_table'}` (short last page).
/// - size 4, limit 2: pages `{[..2..],Cont}`, `{[..2..],Cont}` (full),
///   then `select/1` -> `'$end_of_table'`.
///
/// OTP source: `erl_db_hash.c::match_traverse` -- a chunked traversal returns
/// `am_EOT` in the continuation slot once `got >= chunk_size` is not reached
/// The candidate objects a match spec pins by key, or `None` when it pins none
/// and the query has to scan the table.
///
/// Narrowest first, both behaviour-identical to a full scan because each yields
/// a SUPERSET of matching candidates that the spec then filters:
///   1. `ordered_set` key RANGE: guards bound the key var, so only the in-range
///      slice is walked, in ascending key order.
///   2. bound KEY: the spec pins the key to a literal, so one lookup suffices.
fn keyed_candidates(t: &Table, ms: &MatchSpec) -> Option<Vec<Term>> {
    if let Some(objects) = ms
        .key_range(t.options.keypos)
        .and_then(|(lo, hi)| t.range_objects(lo, hi))
    {
        return Some(objects);
    }
    ms.bound_key(t.options.keypos).map(|key| t.lookup(&key))
}

/// Run `ms` over the table and collect the match-spec results.
///
/// A keyed spec runs over the already-copied narrow candidate set; an unkeyed
/// one scans, running the spec against the table's own stored objects and
/// copying out only what matched. `ordered_set` results come back in ascending
/// key order either way.
fn run_spec(t: &Table, ms: &MatchSpec, env: &MatchEnv) -> Vec<Term> {
    match keyed_candidates(t, ms) {
        Some(objects) => objects
            .iter()
            .filter_map(|object| ms.run_with_env(object, env))
            .collect(),
        None => t.select_scan(ms, env),
    }
}

/// before the slots are exhausted.
fn batch_results(results: Vec<Term>, limit: usize) -> Term {
    if results.is_empty() {
        return atom_term("$end_of_table");
    }
    let take = limit.min(results.len());
    let short_page = take < limit;
    let mut iter = results.into_iter();
    let batch: Vec<Term> = iter.by_ref().take(take).collect();
    let remaining: Vec<Term> = iter.collect();
    // A short page means the scan reached the end within this page: OTP puts
    // `'$end_of_table'` directly in the continuation slot.
    let cont = if short_page {
        atom_term("$end_of_table")
    } else {
        Term::tuple(vec![
            atom_term(SELECT_CONT_TAG),
            vec_to_list(remaining),
            Term::int(limit as i64),
        ])
    };
    Term::tuple(vec![vec_to_list(batch), cont])
}

/// Decode a `select/1` continuation produced by [`batch_results`].
///
/// Returns `(remaining_results, limit)` or `None` if the term is not a
/// well-formed DREAM ETS continuation.
fn decode_continuation(cont: &Term) -> Option<(Vec<Term>, usize)> {
    let ReprView::Tuple(elems) = cont.view() else {
        return None;
    };
    if elems.len() != 3 || atom_name_str(&elems[0])? != SELECT_CONT_TAG {
        return None;
    }
    let remaining = term_to_list(&elems[1])?;
    let ReprView::Int(limit) = elems[2].view() else {
        return None;
    };
    if limit < 1 {
        return None;
    }
    Some((remaining, limit as usize))
}

/// Static `select_replace/2` key-preservation check over a whole match spec.
///
/// Returns `true` iff EVERY clause in `spec_term` provably keeps the table key
/// unchanged. A malformed spec (not a proper list of `{Head, Guards, Body}`
/// 3-tuples) returns `false` -- `select_replace` then raises `badarg`, which
/// also covers the not-a-match-spec case the later compile would have caught.
///
/// This is a direct port of OTP's `db_match_keeps_key`
/// (`erts/emulator/beam/erl_db_util.c:1422`), wired per-clause as the
/// `on_match_validation` hook for `db_select_replace_*`. OTP runs it at
/// compile time, so it fires before any row is touched (badarg on an empty
/// table for a key-changing spec).
fn spec_keeps_key(spec_term: &Term, keypos: usize) -> bool {
    let Some(clauses) = term_to_list(spec_term) else {
        return false;
    };
    if clauses.is_empty() {
        return false;
    }
    clauses.iter().all(|clause| {
        let ReprView::Tuple(parts) = clause.view() else {
            return false;
        };
        if parts.len() != 3 {
            return false;
        }
        clause_keeps_key(&parts[0], &parts[2], keypos)
    })
}

/// Per-clause arm of [`spec_keeps_key`]: `match` is the head pattern, `body`
/// the result-body term. Mirrors `db_match_keeps_key`'s body inspection.
fn clause_keeps_key(match_head: &Term, body: &Term, keypos: usize) -> bool {
    // Body must be a proper list of exactly one element.
    let Some(body_elems) = term_to_list(body) else {
        return false;
    };
    let [single] = body_elems.as_slice() else {
        return false;
    };

    // `'$_'` body returns the matched object verbatim -> key kept.
    if atom_name_str(single) == Some("$_") {
        return true;
    }

    // Otherwise the single body term must be a tuple construction:
    //   `{{ ... }}`        (arity-1 tuple wrapping the tuple)        -> const_mode false
    //   `{const, { ... }}` (arity-2, leading `const` atom)          -> const_mode true
    let ReprView::Tuple(tpl) = single.view() else {
        return false;
    };
    let (body_subterm, const_mode) = if tpl.len() == 2 && atom_name_str(&tpl[0]) == Some("const") {
        (&tpl[1], true)
    } else if tpl.len() == 1 {
        (&tpl[0], false)
    } else {
        return false; // function call or invalid tuple syntax
    };

    // Extract the key element from the head pattern and from the body subterm.
    let Some(match_key) = tuple_key_at(match_head, keypos) else {
        return false;
    };
    let Some(body_key) = tuple_key_at(body_subterm, keypos) else {
        return false;
    };

    if match_eq_body(match_key, body_key, const_mode) {
        return true;
    }
    if const_mode {
        return false; // constant key did not match
    }

    // Special form: `{element, KeyPos, '$_'}` at the key position extracts the
    // original object's key, so the key is preserved.
    if let ReprView::Tuple(bt) = body_key.view()
        && bt.len() == 3
        && atom_name_str(&bt[0]) == Some("element")
        && matches!(bt[1].view(), ReprView::Int(n) if n == keypos as i64)
        && atom_name_str(&bt[2]) == Some("$_")
    {
        return true;
    }
    false
}

/// The 1-based `keypos` element of a tuple term, or `None` if `obj` is not a
/// tuple or is too short. Mirrors OTP `db_getkey`.
fn tuple_key_at(obj: &Term, keypos: usize) -> Option<&Term> {
    let ReprView::Tuple(elems) = obj.view() else {
        return None;
    };
    elems.get(keypos.checked_sub(1)?)
}

/// Structural equality of a match-head key term `a` against a body-construction
/// key term `b`, the port of OTP's `db_match_eq_body`
/// (`erl_db_util.c:1333`).
///
/// In non-`const_mode`, `b`'s tuple constructions are unwrapped: `{{T}}` ->
/// `T` only when `T` is a tuple, while `{const, T}` requeues any shape of `T`
/// in const mode for that subtree. Special match atoms (`_`, `$$`, `$_`, and
/// any `$N` variable while in const mode) never compare equal: they are not
/// literal data, so a body that re-emits them is not a key-preserving constant.
///
/// OTP uses an `ESTACK` here because select-replace validation runs before the
/// bounded match-spec compiler. DREAM likewise carries pending comparisons on
/// an explicit vector so an arbitrarily deep key cannot exhaust native stack.
fn match_eq_body(a: &Term, b: &Term, const_mode: bool) -> bool {
    let mut pending = vec![(a, b, const_mode)];

    while let Some((a, b, const_mode)) = pending.pop() {
        match b.view() {
            ReprView::Cons(b_head, b_tail) => {
                let ReprView::Cons(a_head, a_tail) = a.view() else {
                    return false;
                };
                pending.push((a_tail, b_tail, const_mode));
                pending.push((a_head, b_head, const_mode));
            }
            ReprView::Tuple(parts) => {
                let body_parts = if const_mode {
                    parts
                } else if parts.len() == 1 && matches!(parts[0].view(), ReprView::Tuple(_)) {
                    let ReprView::Tuple(body_parts) = parts[0].view() else {
                        unreachable!("the tuple payload was checked above")
                    };
                    body_parts
                } else if parts.len() == 2 && atom_name_str(&parts[0]) == Some("const") {
                    // OTP switches mode and resumes its outer term switch with
                    // T. It does not require T to be a tuple. Requeueing also
                    // keeps the caller's mode on already-pending siblings,
                    // which is the explicit-worklist equivalent of OTP's
                    // CONST_MODE_OFF stack sentinel.
                    pending.push((a, &parts[1], true));
                    continue;
                } else {
                    return false;
                };

                let ReprView::Tuple(match_parts) = a.view() else {
                    return false;
                };
                if match_parts.len() != body_parts.len() {
                    return false;
                }
                pending.extend(
                    match_parts
                        .iter()
                        .zip(body_parts.iter())
                        .rev()
                        .map(|(match_part, body_part)| (match_part, body_part, const_mode)),
                );
            }
            ReprView::Map(_) | ReprView::HamtMap(_) => {
                // A matched map may carry unknown extra pairs.
                return false;
            }
            _ => {
                // Immediates and other boxed values must be exactly equal and
                // must not be match syntax.
                if let Some(name) = atom_name_str(b) {
                    if name == "_" || name == "$$" || name == "$_" {
                        return false;
                    }
                    if const_mode && is_dollar_var(name) {
                        return false;
                    }
                }
                if a != b {
                    return false;
                }
            }
        }
    }

    true
}

/// `true` if `name` is a `'$N'` match-spec variable atom (`$0`, `$1`, ...).
fn is_dollar_var(name: &str) -> bool {
    name.strip_prefix('$')
        .is_some_and(|rest| !rest.is_empty() && rest.bytes().all(|c| c.is_ascii_digit()))
}

/// Build a `select_delete`-equivalent spec for `ets:match_delete/2`:
/// `[{Pattern, [], [true]}]`.
fn build_match_delete_spec(pattern: &Term) -> Term {
    let body = vec_to_list(vec![atom_term("true")]);
    let clause = Term::tuple(vec![pattern.clone(), Term::nil(), body]);
    vec_to_list(vec![clause])
}

/// Build a match spec term `[{Pattern, [], '$$'}]`.
fn build_dollar_dollar_spec(pattern: &Term) -> Term {
    use crate::match_spec::vec_to_list;
    // OTP `ms_from_pattern('$$', Pattern)` builds `[{Pattern, [], ['$$']}]` --
    // the body is a single-element LIST, not a bare atom. See `ets:match/2`.
    let body = vec_to_list(vec![atom_term("$$")]);
    let clause = Term::tuple(vec![pattern.clone(), Term::nil(), body]);
    vec_to_list(vec![clause])
}

/// Build a match spec term `[{Pattern, [], ['$_']}]`.
fn build_dollar_underscore_spec(pattern: &Term) -> Term {
    use crate::match_spec::vec_to_list;
    // OTP `ms_from_pattern('$_', Pattern)` builds `[{Pattern, [], ['$_']}]`.
    // See `ets:match_object/2`.
    let body = vec_to_list(vec![atom_term("$_")]);
    let clause = Term::tuple(vec![pattern.clone(), Term::nil(), body]);
    vec_to_list(vec![clause])
}

/// Parse a `{Pos, Value}` tuple or a list of `{Pos, Value}` tuples into a
/// `Vec<(usize, Term)>`.
///
/// Returns `Err(EtsError::BadArg)` if the input is not a tuple or list of
/// 2-tuples where the first element is a positive integer.
///
/// OTP source: `erl_db.c::do_update_element` -- the input normalisation that
/// wraps a single tuple in a cons-list before iteration (line ~1390).
/// Build the default object that `ets:update_counter/4` inserts when the key
/// is absent, mirroring OTP's `db_lookup_dbterm_hash` (`erl_db_hash.c`):
/// `htop[keypos] = key`. The default tuple's own key element is overwritten
/// with the lookup `key`, so callers may pass any placeholder there. If the
/// default is not a tuple, or is shorter than `keypos` (cannot hold the key),
/// the operation is `badarg`.
///
/// OTP source: `erl_db_hash.c::db_lookup_dbterm_hash` (the `obj != THE_NON_VALUE`
/// branch copies the default and assigns the key element to the lookup Key).
fn default_with_key(default: &Term, key: Term, keypos: usize) -> Result<Term, EtsError> {
    let ReprView::Tuple(elems) = default.view() else {
        return Err(EtsError::BadArg);
    };
    if keypos == 0 || keypos > elems.len() {
        return Err(EtsError::BadArg);
    }
    let mut new_elems: Vec<Term> = elems.to_vec();
    new_elems[keypos - 1] = key;
    Ok(Term::tuple(new_elems))
}

fn parse_pos_val_list(pos_val: &Term) -> Result<Vec<(usize, Term)>, EtsError> {
    let list = if matches!(pos_val.view(), ReprView::Tuple(_)) {
        vec![pos_val.clone()]
    } else {
        term_to_list(pos_val).ok_or(EtsError::BadArg)?
    };
    let mut result = Vec::with_capacity(list.len());
    for item in list {
        let ReprView::Tuple(elems) = item.view() else {
            return Err(EtsError::BadArg);
        };
        if elems.len() != 2 {
            return Err(EtsError::BadArg);
        }
        let pos = match elems[0].view() {
            ReprView::Int(n) if n >= 1 => n as usize,
            _ => return Err(EtsError::BadArg),
        };
        result.push((pos, elems[1].clone()));
    }
    Ok(result)
}

/// Parse an `update_counter` operation argument into a `Vec<CounterOp>` and
/// a flag indicating whether the original input was a list (affecting the
/// return shape of `update_counter`).
///
/// `keypos` is the table's 1-based key position, used to expand a plain
/// integer `Incr` into a `{keypos+1, Incr}` op per OTP semantics.
///
/// Accepts:
/// - A plain integer `Incr` -- a single `(keypos+1, Incr)` op; `returns_list = false`.
/// - A `{Pos, Incr}` tuple -- single op; `returns_list = false`.
/// - A `{Pos, Incr, Threshold, WarpTo}` tuple -- single op with wrap;
///   `returns_list = false`.
/// - A list of the above tuple forms -- multiple ops; `returns_list = true`.
///
/// OTP source: `erl_db.c::do_update_counter` normalisation (lines ~1526-1540).
fn parse_counter_ops(upop: &Term, keypos: usize) -> Result<(Vec<CounterOp>, bool), EtsError> {
    match upop.view() {
        ReprView::Int(_) | ReprView::BigInt(_) => {
            // Plain integer (small or big): OTP creates {keypos+1, Incr} as the
            // single op.  OTP: `if (is_integer(arg3))` -- `is_integer` covers both
            // smalls and bignums (erl_db.c line ~1526).
            Ok((
                vec![CounterOp {
                    pos: keypos + 1,
                    incr: upop.clone(),
                    warp: None,
                }],
                false,
            ))
        }
        ReprView::Tuple(elems) => {
            let op = parse_single_counter_op(elems)?;
            Ok((vec![op], false))
        }
        _ => {
            // Try as list of ops.
            let list = term_to_list(upop).ok_or(EtsError::BadArg)?;
            if list.is_empty() {
                return Err(EtsError::BadArg);
            }
            let mut ops = Vec::with_capacity(list.len());
            for item in list {
                let ReprView::Tuple(elems) = item.view() else {
                    return Err(EtsError::BadArg);
                };
                ops.push(parse_single_counter_op(elems)?);
            }
            Ok((ops, true))
        }
    }
}

/// Parse a single counter op from a tuple's element slice.
///
/// Handles arity 2 `{Pos, Incr}` and arity 4 `{Pos, Incr, Threshold, WarpTo}`.
///
/// OTP source: `do_update_counter` arityval switch (case 2 and case 4,
/// lines ~1556-1600).
/// Return `true` if `t` is an integer term (small or big).
///
/// OTP's validation uses `is_integer(x)` which accepts both smalls and
/// bignums; see `erl_db.c::do_update_counter` lines 1560-1580.
#[inline]
fn is_integer_term(t: &Term) -> bool {
    matches!(t.view(), ReprView::Int(_) | ReprView::BigInt(_))
}

fn parse_single_counter_op(elems: &[Term]) -> Result<CounterOp, EtsError> {
    match elems.len() {
        2 => {
            // Position must be a small positive integer; OTP uses `is_small(tpl[1])`
            // (erl_db.c line 1572).
            let pos = match elems[0].view() {
                ReprView::Int(n) if n >= 1 => n as usize,
                _ => return Err(EtsError::BadArg),
            };
            // Incr may be small or big: OTP checks `is_big(incr)` as valid
            // (erl_db.c line 1576).
            if !is_integer_term(&elems[1]) {
                return Err(EtsError::BadArg);
            }
            Ok(CounterOp {
                pos,
                incr: elems[1].clone(),
                warp: None,
            })
        }
        4 => {
            let pos = match elems[0].view() {
                ReprView::Int(n) if n >= 1 => n as usize,
                _ => return Err(EtsError::BadArg),
            };
            if !is_integer_term(&elems[1]) {
                return Err(EtsError::BadArg);
            }
            // Threshold and WarpTo also accept big integers per OTP's
            // `is_not_integer(tpl[3])` check and the `is_big(warp)` heap
            // allocation (erl_db.c lines 1560-1566).
            if !is_integer_term(&elems[2]) {
                return Err(EtsError::BadArg);
            }
            if !is_integer_term(&elems[3]) {
                return Err(EtsError::BadArg);
            }
            Ok(CounterOp {
                pos,
                incr: elems[1].clone(),
                warp: Some((elems[2].clone(), elems[3].clone())),
            })
        }
        _ => Err(EtsError::BadArg),
    }
}

/// Parse `ets:new/2` option list into `TableOptions`.
///
/// OTP source: `erts/emulator/beam/erl_db.c::ets_new_2` option-parsing loop.
///
/// # Errors
///
/// Returns [`EtsError::BadArg`] if `opts_term` is not a proper list, an
/// option atom or tuple key is unrecognised, an option value has the wrong
/// shape (non-boolean, non-pid heir, etc.), or `write_concurrency` requests
/// explicit lock counts on an `ordered_set`. Returns
/// [`EtsError::BadKeyPos`] if `{keypos, N}` gives `N < 1`.
pub fn parse_table_options(opts_term: &Term) -> Result<TableOptions, EtsError> {
    let opts_list = term_to_list(opts_term).ok_or(EtsError::BadArg)?;
    let mut opts = TableOptions::default();

    for opt in opts_list {
        match opt.view() {
            ReprView::Atom(a) => match a.atom().as_str() {
                "set" => opts.table_type = TableType::Set,
                "bag" => opts.table_type = TableType::Bag,
                "duplicate_bag" => opts.table_type = TableType::DuplicateBag,
                "ordered_set" => opts.table_type = TableType::OrderedSet,
                "public" => opts.access = AccessMode::Public,
                "protected" => opts.access = AccessMode::Protected,
                "private" => opts.access = AccessMode::Private,
                "named_table" => opts.named_table = true,
                "compressed" => opts.compressed = true,
                _ => return Err(EtsError::BadArg),
            },
            ReprView::Tuple(elems) if elems.len() == 2 => {
                let key_name = if let ReprView::Atom(a) = elems[0].view() {
                    a.atom().as_str()
                } else {
                    return Err(EtsError::BadArg);
                };
                match key_name {
                    "keypos" => {
                        if let ReprView::Int(n) = elems[1].view() {
                            if n < 1 {
                                return Err(EtsError::BadKeyPos);
                            }
                            opts.keypos = n as usize;
                        } else {
                            return Err(EtsError::BadArg);
                        }
                    }
                    "read_concurrency" => {
                        // Strict boolean: OTP raises badarg on non-bool values.
                        opts.read_concurrency = parse_bool_opt(&elems[1])?;
                    }
                    "write_concurrency" => {
                        // OTP also accepts `auto` (same as true) and the debug
                        // lock-count tuple; DREAM stores a boolean.  Non-bool /
                        // unrecognised values raise badarg.
                        opts.write_concurrency = parse_write_concurrency_opt(&elems[1])?;
                    }
                    "decentralized_counters" => {
                        // OTP: `{decentralized_counters, boolean()}` selects
                        // per-scheduler size/memory counters. DREAM stores it
                        // for read-back but still uses one exact counter.
                        // Non-bool values raise badarg.
                        // OTP source: `erl_db.c::ets_new_2` `am_decentralized_counters`.
                        opts.decentralized_counters = parse_bool_opt(&elems[1])?;
                    }
                    "heir" => {
                        match elems[1].view() {
                            ReprView::Atom(a) if a.atom().as_str() == "none" => {
                                opts.heir = HeirConfig::None;
                            }
                            ReprView::Pid(p) => {
                                // OTP's two-element shorthand stores
                                // THE_NON_VALUE: ownership transfers to the
                                // heir, but no ETS-TRANSFER message is sent.
                                opts.heir = HeirConfig::Pid {
                                    pid: p.clone(),
                                    data: None,
                                };
                            }
                            _ => return Err(EtsError::BadArg),
                        }
                    }
                    _ => return Err(EtsError::BadArg),
                }
            }
            ReprView::Tuple(elems) if elems.len() == 3 => {
                let key_name = if let ReprView::Atom(a) = elems[0].view() {
                    a.atom().as_str()
                } else {
                    return Err(EtsError::BadArg);
                };
                if key_name == "heir" {
                    if let ReprView::Pid(p) = elems[1].view() {
                        // Detach off-heap (see the `setopts` heir path): the data
                        // is retained in the table config and read into the
                        // owner-exit transfer message, so a sharing `clone` would
                        // dangle after the creating process GCs.
                        let data = Stored::detach(&elems[2]);
                        opts.heir = HeirConfig::Pid {
                            pid: p.clone(),
                            data: Some(data),
                        };
                    } else {
                        return Err(EtsError::BadArg);
                    }
                } else {
                    return Err(EtsError::BadArg);
                }
            }
            _ => return Err(EtsError::BadArg),
        }
    }
    // `{write_concurrency, {debug_hash_fixed_number_of_locks, N}}` is hash-only.
    // OTP rejects it for `ordered_set` regardless of access mode: the CA-tree
    // path (`erl_db.c::ets_new_2` line 2726) and the plain tree-table fallback
    // (line 2755) both `BIF_ERROR(BADARG)` on an explicit lock granularity. The
    // type may appear anywhere in the option list, so this is checked once the
    // whole list is parsed.
    if opts.table_type == TableType::OrderedSet
        && matches!(opts.write_concurrency, WriteConcurrency::ExplicitLocks(_))
    {
        return Err(EtsError::BadArg);
    }
    Ok(opts)
}

/// Parse a strict boolean ETS option value (`read_concurrency`,
/// `decentralized_counters`).
///
/// OTP accepts only the atoms `true` and `false`; every other term breaks the
/// option loop and raises `badarg` (`erl_db.c::ets_new_2` `am_read_concurrency`
/// / `am_decentralized_counters` arms, lines 2659-2680). DREAM previously
/// coerced non-boolean values (`1`, `foo`, ...) to `false` -- a silent BEAM
/// divergence.
fn parse_bool_opt(t: &Term) -> Result<bool, EtsError> {
    match t.view() {
        ReprView::Atom(a) => match a.atom().as_str() {
            "true" => Ok(true),
            "false" => Ok(false),
            _ => Err(EtsError::BadArg),
        },
        _ => Err(EtsError::BadArg),
    }
}

/// OTP `erl_db.c::DB_WRITE_CONCURRENCY_MIN_LOCKS` / `DB_WRITE_CONCURRENCY_MAX_LOCKS`
/// (lines 65-66): the accepted range for a
/// `{debug_hash_fixed_number_of_locks, N}` request. Outside it, `ets_new_2`
/// breaks the option loop and raises `badarg` (lines 2645-2646).
const DB_WRITE_CONCURRENCY_MIN_LOCKS: i64 = 1;
const DB_WRITE_CONCURRENCY_MAX_LOCKS: i64 = 32768;

/// Parse a `write_concurrency` option value into its retained tri-state form.
///
/// OTP accepts `true`, `false`, `auto`, and the debug tuple
/// `{debug_hash_fixed_number_of_locks, N}`; every other term breaks the option
/// loop and raises `badarg` (`erl_db.c::ets_new_2` `am_write_concurrency` arm,
/// lines 2619-2657). Unlike the other forms, the tuple's `N` is *not* echoed
/// back verbatim: OTP reduces it to the hash backend's actual lock count
/// (`erl_db_hash.c` lines 1044-1049), and it is bounded to `[1, 32768]` at parse
/// time (lines 2645-2646). We store the reduced count so `ets:info/2` echoes the
/// running table. The `ordered_set` + tuple combination is rejected later, once
/// the full option list (hence the table type) is known -- see
/// [`parse_table_options`].
fn parse_write_concurrency_opt(t: &Term) -> Result<WriteConcurrency, EtsError> {
    match t.view() {
        ReprView::Atom(a) => match a.atom().as_str() {
            "true" => Ok(WriteConcurrency::On),
            "auto" => Ok(WriteConcurrency::Auto),
            "false" => Ok(WriteConcurrency::Off),
            _ => Err(EtsError::BadArg),
        },
        ReprView::Tuple(stp)
            if stp.len() == 2
                && matches!(stp[0].view(), ReprView::Atom(a)
                    if a.atom().as_str() == "debug_hash_fixed_number_of_locks") =>
        {
            // OTP requires a small integer in [1, 32768]; a bignum (never small)
            // or an out-of-range value breaks the option loop -> badarg. A
            // `ReprView::Int` is DREAM's small-integer view, so bignums fall
            // through to `_` and are rejected, matching OTP.
            let requested = match stp[1].view() {
                ReprView::Int(n)
                    if (DB_WRITE_CONCURRENCY_MIN_LOCKS..=DB_WRITE_CONCURRENCY_MAX_LOCKS)
                        .contains(&n) =>
                {
                    n as u32
                }
                _ => return Err(EtsError::BadArg),
            };
            Ok(WriteConcurrency::ExplicitLocks(
                WriteConcurrency::explicit_nlocks(requested),
            ))
        }
        _ => Err(EtsError::BadArg),
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use dreamvm_term::ReprView;

    fn test_domain() -> &'static VmIdentityDomain {
        static DOMAIN: std::sync::OnceLock<VmIdentityDomain> = std::sync::OnceLock::new();
        DOMAIN.get_or_init(VmIdentityDomain::new)
    }

    fn new_registry() -> EtsRegistry {
        EtsRegistry::new(test_domain().clone())
    }

    fn make_pid(id: u32) -> DreamPid {
        test_domain().mint_pid(id, 0).expect("test pid")
    }

    fn authority_registry(owner_id: u32) -> (EtsRegistry, DreamPid) {
        let domain = VmIdentityDomain::new();
        let owner = domain.mint_pid(owner_id, 0).expect("test owner");
        (EtsRegistry::new(domain), owner)
    }

    fn atom(s: &str) -> Term {
        let a = erly_symbols::Atom::from_utf8(s.as_bytes()).expect("valid ascii atom");
        Term::atom(a)
    }

    #[test]
    fn atom_name_str_borrows_the_term_atom() {
        let value = atom("borrowed_name");
        let ReprView::Atom(atom) = value.view() else {
            panic!("expected atom");
        };

        assert!(std::ptr::eq(
            atom_name_str(&value).expect("atom name"),
            atom.atom().as_str(),
        ));
    }

    fn int(n: i64) -> Term {
        Term::int(n)
    }

    fn tuple(elems: Vec<Term>) -> Term {
        Term::tuple(elems)
    }

    fn list_term(v: Vec<Term>) -> Term {
        vec_to_list(v)
    }

    fn deeply_nested_guard() -> Term {
        let mut guard = atom("true");
        for n in 0..crate::match_spec::MAX_COMPILE_DEPTH {
            guard = tuple(vec![
                atom("or"),
                tuple(vec![atom("=:="), int(i64::from(n)), atom("$1")]),
                guard,
            ]);
        }
        guard
    }

    fn deeply_nested_match_spec() -> Term {
        list_term(vec![tuple(vec![
            tuple(vec![atom("$1"), atom("_")]),
            list_term(vec![deeply_nested_guard()]),
            list_term(vec![atom("$_")]),
        ])])
    }

    fn deeply_nested_pattern() -> Term {
        let mut pattern = atom("key");
        for _ in 0..crate::match_spec::MAX_COMPILE_DEPTH + 16 {
            pattern = list_term(vec![pattern]);
        }
        pattern
    }

    fn deeply_nested_select_replace_spec() -> Term {
        let mut head_key = atom("key");
        let mut body_key = atom("key");
        for _ in 0..crate::match_spec::MAX_COMPILE_DEPTH + 16 {
            head_key = list_term(vec![head_key]);
            body_key = list_term(vec![body_key]);
        }
        let head = tuple(vec![head_key, atom("$1")]);
        let replacement = tuple(vec![body_key, atom("$1")]);
        let body_expr = tuple(vec![replacement]);
        list_term(vec![tuple(vec![
            head,
            Term::nil(),
            list_term(vec![body_expr]),
        ])])
    }

    fn key_changing_then_deep_select_replace_spec() -> Term {
        let changing_head = tuple(vec![atom("key"), atom("$1")]);
        let changing_replacement = tuple(vec![atom("changed"), atom("$1")]);
        let changing_clause = tuple(vec![
            changing_head,
            Term::nil(),
            list_term(vec![tuple(vec![changing_replacement])]),
        ]);
        let deep_clause = tuple(vec![
            tuple(vec![atom("key"), atom("$1")]),
            list_term(vec![deeply_nested_guard()]),
            list_term(vec![atom("$_")]),
        ]);
        list_term(vec![changing_clause, deep_clause])
    }

    fn default_opts() -> TableOptions {
        TableOptions::default()
    }

    fn table_is_fixed(reg: &EtsRegistry, id: TableId, caller: &DreamPid) -> bool {
        let value = reg.info_item(&id.to_term(), caller, "fixed").unwrap();
        match value.view() {
            ReprView::Atom(a) if a.atom().as_str() == "true" => true,
            ReprView::Atom(a) if a.atom().as_str() == "false" => false,
            _ => panic!("ets:info(T, fixed) returned an invalid value: {value:?}"),
        }
    }

    // -----------------------------------------------------------------------
    // Registry creation and lookup
    // -----------------------------------------------------------------------

    #[test]
    fn new_table_assigns_increasing_ids() {
        let mut reg = new_registry();
        let owner = make_pid(1);
        let id1 = reg
            .new_table(atom("t1"), default_opts(), owner.clone())
            .unwrap();
        let id2 = reg.new_table(atom("t2"), default_opts(), owner).unwrap();
        assert!(id1.0 < id2.0);
    }

    #[test]
    fn get_by_id_returns_table() {
        let mut reg = new_registry();
        let owner = make_pid(1);
        let id = reg.new_table(atom("t"), default_opts(), owner).unwrap();
        assert!(reg.get_by_id(id).is_some());
    }

    #[test]
    fn get_by_id_missing_returns_none() {
        let reg = new_registry();
        assert!(reg.get_by_id(TableId(999)).is_none());
    }

    #[test]
    fn named_table_can_be_looked_up_by_name() {
        let mut reg = new_registry();
        let owner = make_pid(1);
        let mut opts = default_opts();
        opts.named_table = true;
        reg.new_table(atom("my_table"), opts, owner).unwrap();
        assert!(reg.get_by_name("my_table").is_some());
    }

    #[test]
    fn named_table_conflict_returns_error() {
        let mut reg = new_registry();
        let owner = make_pid(1);
        let mut opts = default_opts();
        opts.named_table = true;
        reg.new_table(atom("clash"), opts.clone(), owner.clone())
            .unwrap();
        let result = reg.new_table(atom("clash"), opts, owner);
        assert_eq!(result, Err(EtsError::AlreadyExists));
    }

    #[test]
    fn new_table_rejects_non_atom_name_even_when_unnamed() {
        let mut reg = new_registry();
        let owner = make_pid(1);
        assert_eq!(
            reg.new_table(
                tuple(vec![atom("not"), atom("an_atom")]),
                default_opts(),
                owner
            ),
            Err(EtsError::BadArg)
        );
        assert_eq!(
            reg.table_count(),
            0,
            "failed creation must allocate no table"
        );
    }

    #[test]
    fn equal_looking_external_tid_cannot_resolve_local_table() {
        let (mut reg, owner) = authority_registry(1);
        let id = reg.new_table(atom("t"), default_opts(), owner).unwrap();
        let tid = reg.tid_term_for(id).unwrap();
        let ReprView::Ref(reference) = tid.view() else {
            panic!("ETS tid must be a reference");
        };
        let external = Term::reference(DreamRef::external(reference.to_erly()));

        assert!(matches!(reg.resolve(&external), Err(EtsError::NoSuchTable)));
        assert!(reg.resolve(&tid).is_ok());
    }

    #[test]
    fn equal_looking_foreign_domain_tid_cannot_resolve_local_table() {
        let (mut reg, owner) = authority_registry(1);
        let id = reg.new_table(atom("t"), default_opts(), owner).unwrap();
        let tid = reg.tid_term_for(id).unwrap();
        let ReprView::Ref(reference) = tid.view() else {
            panic!("ETS tid must be a reference");
        };
        let foreign_domain = VmIdentityDomain::new();
        let words = reference.ids();
        let foreign = Term::reference(
            foreign_domain
                .mint_magic_ref([words[0], words[1], words[2]])
                .expect("ETS magic-reference words"),
        );

        assert!(matches!(reg.resolve(&foreign), Err(EtsError::NoSuchTable)));
        assert!(reg.resolve(&tid).is_ok());
    }

    #[test]
    fn equal_looking_external_heir_cannot_receive_table_authority() {
        let (mut reg, owner) = authority_registry(1);
        let local_heir = reg.identity_domain().mint_pid(2, 0).expect("local heir");
        let mut opts = default_opts();
        opts.heir = HeirConfig::Pid {
            pid: DreamPid::external(local_heir.to_erly()),
            data: Some(Stored::detach(&atom("gift"))),
        };

        assert_eq!(reg.new_table(atom("t"), opts, owner), Err(EtsError::BadArg));
    }

    #[test]
    fn same_visible_foreign_and_external_callers_cannot_access_public_table() {
        let (mut reg, owner) = authority_registry(1);
        let opts = TableOptions {
            access: AccessMode::Public,
            ..default_opts()
        };
        let id = reg
            .new_table(atom("public_table"), opts, owner.clone())
            .expect("local owner creates table");
        let tid = reg.tid_term_for(id).expect("table tid");
        let foreign_domain = VmIdentityDomain::new();
        let foreign = foreign_domain
            .mint_pid(owner.id(), owner.serial())
            .expect("same-number foreign caller");
        let external = DreamPid::external(owner.to_erly());

        assert_eq!(
            reg.lookup(&tid, &foreign, int(1)),
            Err(EtsError::AccessDenied)
        );
        assert_eq!(
            reg.lookup(&tid, &external, int(1)),
            Err(EtsError::AccessDenied)
        );
        assert_eq!(
            reg.insert(&tid, &foreign, Term::tuple(vec![int(1), int(2)])),
            Err(EtsError::AccessDenied)
        );
        assert_eq!(
            reg.insert(&tid, &external, Term::tuple(vec![int(1), int(2)])),
            Err(EtsError::AccessDenied)
        );
        assert!(reg.lookup(&tid, &owner, int(1)).is_ok());
    }

    // -----------------------------------------------------------------------
    // delete_table
    // -----------------------------------------------------------------------

    #[test]
    fn delete_table_removes_it_from_registry() {
        let mut reg = new_registry();
        let owner = make_pid(1);
        let id = reg.new_table(atom("t"), default_opts(), owner).unwrap();
        reg.delete_table(id).unwrap();
        assert!(reg.get_by_id(id).is_none());
    }

    #[test]
    fn delete_nonexistent_table_returns_error() {
        let mut reg = new_registry();
        let result = reg.delete_table(TableId(999));
        assert_eq!(result, Err(EtsError::NoSuchTable));
    }

    // -----------------------------------------------------------------------
    // delete/1 (BIF-level, caller-aware)
    // -----------------------------------------------------------------------

    #[test]
    fn delete_by_owner_destroys_table_and_returns_true() {
        // OTP: ets:delete(T) returns true; table is gone after.
        let mut reg = new_registry();
        let owner = make_pid(1);
        let id = reg
            .new_table(atom("t"), default_opts(), owner.clone())
            .unwrap();
        let tid = id.to_term();
        let result = reg.delete(&tid, &owner).unwrap();
        assert_eq!(result, atom("true"));
        assert!(reg.get_by_id(id).is_none());
    }

    #[test]
    fn delete_public_table_by_non_owner_succeeds() {
        // OTP 29.0.5: `ets:delete/1` requires write access (DB_WRITE ==
        // DB_PUBLIC). A `public` table is therefore destroyable by ANY
        // process, not just the owner -- OTP transfers ownership to the
        // caller and frees it. This is the mnesia transient-index path
        // (`mnesia_index:delete_transient_index/3` runs in the dumper,
        // not the index owner).
        let mut reg = new_registry();
        let owner = make_pid(1);
        let other = make_pid(2);
        let mut opts = default_opts();
        opts.access = AccessMode::Public;
        let id = reg.new_table(atom("t"), opts, owner.clone()).unwrap();
        let tid = id.to_term();
        let result = reg.delete(&tid, &other).unwrap();
        assert_eq!(result, atom("true"));
        // Table is gone.
        assert!(reg.get_by_id(id).is_none());
    }

    #[test]
    fn delete_protected_table_by_non_owner_returns_access_denied() {
        // OTP 29.0.5: a `protected` (or `private`) table lacks DB_PUBLIC, so
        // a non-owner `ets:delete/1` raises badarg (EXI_ACCESS). The owner
        // may still destroy it.
        let mut reg = new_registry();
        let owner = make_pid(1);
        let other = make_pid(2);
        let mut opts = default_opts();
        opts.access = AccessMode::Protected;
        let id = reg.new_table(atom("t"), opts, owner.clone()).unwrap();
        let tid = id.to_term();
        let result = reg.delete(&tid, &other);
        assert_eq!(result, Err(EtsError::AccessDenied));
        // Table must still exist.
        assert!(reg.get_by_id(id).is_some());
        // The owner can destroy it.
        assert_eq!(reg.delete(&tid, &owner).unwrap(), atom("true"));
        assert!(reg.get_by_id(id).is_none());
    }

    #[test]
    fn delete_private_table_by_non_owner_returns_access_denied() {
        // OTP 29.0.5: `private` tables also lack DB_PUBLIC -> non-owner
        // delete is badarg.
        let mut reg = new_registry();
        let owner = make_pid(1);
        let other = make_pid(2);
        let mut opts = default_opts();
        opts.access = AccessMode::Private;
        let id = reg.new_table(atom("t"), opts, owner.clone()).unwrap();
        let tid = id.to_term();
        let result = reg.delete(&tid, &other);
        assert_eq!(result, Err(EtsError::AccessDenied));
        assert!(reg.get_by_id(id).is_some());
    }

    #[test]
    fn delete_no_such_table_returns_no_such_table() {
        // OTP: ets:delete on a non-existent Tid raises badarg.
        let mut reg = new_registry();
        let owner = make_pid(1);
        let bad_tid = Term::int(9999);
        let result = reg.delete(&bad_tid, &owner);
        assert_eq!(result, Err(EtsError::NoSuchTable));
    }

    #[test]
    fn delete_removes_named_table_from_name_index() {
        // Named tables must also be removed from the name index.
        let mut reg = new_registry();
        let owner = make_pid(1);
        let mut opts = default_opts();
        opts.named_table = true;
        let id = reg.new_table(atom("named_t"), opts, owner.clone()).unwrap();
        let tid = id.to_term();
        reg.delete(&tid, &owner).unwrap();
        assert!(reg.get_by_name("named_t").is_none());
    }

    // -----------------------------------------------------------------------
    // insert / lookup / member
    // -----------------------------------------------------------------------

    #[test]
    fn insert_and_lookup_roundtrip() {
        let mut reg = new_registry();
        let owner = make_pid(1);
        let id = reg
            .new_table(atom("t"), default_opts(), owner.clone())
            .unwrap();
        let tid = id.to_term();
        let obj = tuple(vec![int(42), int(100)]);
        reg.insert(&tid, &owner, obj.clone()).unwrap();
        let result = reg.lookup(&tid, &owner, int(42)).unwrap();
        let elems = term_to_list(&result).unwrap();
        assert_eq!(elems, vec![obj]);
    }

    // Regression: a NAMED protected table must resolve identically for
    // `lookup`-by-key, `select`, `tab2list`, and `match` -- all addressed by
    // the table NAME atom (as `global:registered_names/0` does), for both the
    // owner and a non-owner reader. This is the `global_names` visibility
    // scenario: `ets:insert(global_names, {Name,Pid,Method,Ref})` lands and an
    // immediate `ets:lookup(global_names, Name)` returns it, yet a later
    // `ets:select(global_names, [{{'$1','$2','$3','$4'},[],['$1']}])` (and
    // `tab2list`) read EMPTY. OTP `erl_db.c` resolves the named-table id once
    // (`meta_name_tab` -> `DbTable`) and every op -- `ets_lookup_2`,
    // `ets_select_2`, `ets_match_object_2`, `tab2list` -- traverses the SAME
    // `DbTable`, so all readers (any process, protected access) see the same
    // committed rows.
    #[test]
    fn named_protected_table_lookup_select_tab2list_match_all_see_the_row() {
        let mut reg = new_registry();
        let owner = make_pid(1);
        let reader = make_pid(2); // a NON-owner reader
        let mut opts = default_opts();
        opts.named_table = true; // protected by default -- the global_names shape
        reg.new_table(atom("global_names"), opts, owner.clone())
            .unwrap();

        // Address the table by NAME, exactly as global.erl does.
        let name = atom("global_names");
        let row = tuple(vec![atom("myglobal"), int(7), atom("random"), int(99)]);
        reg.insert(&name, &owner, row.clone()).unwrap();

        // lookup-by-key resolves (the reported "lookup finds it") for owner.
        let looked = reg.lookup(&name, &owner, atom("myglobal")).unwrap();
        assert_eq!(
            term_to_list(&looked).unwrap(),
            vec![row.clone()],
            "lookup-by-key must return the inserted row"
        );

        // The match spec `global:registered_names/0` actually runs.
        let spec = list_term(vec![tuple(vec![
            tuple(vec![atom("$1"), atom("$2"), atom("$3"), atom("$4")]),
            list_term(vec![]),
            list_term(vec![atom("$1")]),
        ])]);

        // select / tab2list / match must ALL see the row, from owner AND a
        // non-owner reader. These are the ops that read EMPTY in the defect.
        for caller in [&owner, &reader] {
            let selected = reg.select(&name, caller, &spec).unwrap();
            assert_eq!(
                term_to_list(&selected).unwrap(),
                vec![atom("myglobal")],
                "select on the named table must see the row (caller {caller})"
            );

            let listed = reg.tab2list(&name, caller).unwrap();
            assert_eq!(
                term_to_list(&listed).unwrap(),
                vec![row.clone()],
                "tab2list on the named table must see the row (caller {caller})"
            );

            let match_pat = tuple(vec![atom("$1"), atom("$2"), atom("$3"), atom("$4")]);
            let matched = reg.match_pattern(&name, caller, &match_pat).unwrap();
            assert_eq!(
                term_to_list(&matched).unwrap().len(),
                1,
                "match on the named table must see the row (caller {caller})"
            );
        }
    }

    // C4 off-heap copy-OUT invariant (design section 3.3): a value read from an
    // ETS table must be an INDEPENDENT copy in the reader's arena, NOT a share
    // of the table's off-heap storage. `ets:lookup` always copied out; the scan
    // family (`tab2list`/`select`/`slot`/`foldr`) did NOT -- they plain-cloned,
    // which under the `unsafe-arena` flip is a WORD copy that SHARES the off-heap
    // cells (cons word verbatim, tuple `Arc` bumped) into the reader. A later
    // in-place table mutation (`ets:update_element`, which mutates the stored
    // `Arc<Boxed::Tuple>` interior via `view_mut`) would then be observed
    // through the previously-read SHARED reference, and the reader's GC could
    // relocate/reap the shared cells out from under the table -- the live
    // `global_names` defect (`lookup` finds the row; a later `select`/`tab2list`
    // reads EMPTY). With copy-OUT the read is severed from the table: the
    // captured result is frozen at read time. OTP's `db_match_traverse` copies
    // each matched object out the same way (`erl_db.c`). This is observable
    // WITHOUT a GC: under sharing the captured read mutates with the table.
    #[test]
    fn ets_reads_are_independent_copies_not_shares_of_table_storage() {
        let mut reg = new_registry();
        let owner = make_pid(1);
        let id = reg
            .new_table(atom("t"), default_opts(), owner.clone())
            .unwrap();
        let tid = id.to_term();

        // A 4-element row keyed on element 1 (the global_names shape).
        let row = tuple(vec![atom("k"), int(1), int(2), int(3)]);
        reg.insert(&tid, &owner, row.clone()).unwrap();

        // Capture a read via each scan-family op BEFORE the mutation.
        let via_tab2list = reg.tab2list(&tid, &owner).unwrap();
        // `[{'$1', [], ['$1']}]` -- bind the whole object to `$1`, return it.
        let spec = list_term(vec![tuple(vec![
            atom("$1"),
            list_term(vec![]),
            list_term(vec![atom("$1")]),
        ])]);
        let via_select = reg.select(&tid, &owner, &spec).unwrap();
        let via_slot = reg.slot(&tid, &owner, &int(0)).unwrap();

        // Mutate the stored row in place: set element 2 to a new value.
        reg.update_element(&tid, &owner, atom("k"), &tuple(vec![int(2), int(999)]))
            .unwrap();

        // The captured reads must STILL reflect the value at read time (1), NOT
        // the post-mutation value (999). A shared read would observe 999.
        let expect = vec![row.clone()];
        assert_eq!(
            term_to_list(&via_tab2list).unwrap(),
            expect,
            "tab2list result must be an independent copy, not a share of the \
             table's off-heap storage"
        );
        assert_eq!(
            term_to_list(&via_select).unwrap(),
            expect,
            "select result must be an independent copy"
        );
        assert_eq!(
            term_to_list(&via_slot).unwrap(),
            expect,
            "slot result must be an independent copy"
        );

        // And the table itself does reflect the mutation (sanity: the update
        // landed; the reads were copied out, the table was not).
        let after = reg.lookup(&tid, &owner, atom("k")).unwrap();
        assert_eq!(
            term_to_list(&after).unwrap(),
            vec![tuple(vec![atom("k"), int(999), int(2), int(3)])],
            "the table row must reflect the in-place update"
        );
    }

    #[test]
    fn member_returns_true_after_insert() {
        let mut reg = new_registry();
        let owner = make_pid(1);
        let id = reg
            .new_table(atom("t"), default_opts(), owner.clone())
            .unwrap();
        let tid = id.to_term();
        reg.insert(&tid, &owner, tuple(vec![int(7), int(0)]))
            .unwrap();
        let result = reg.member(&tid, &owner, int(7)).unwrap();
        assert_eq!(result, atom("true"));
    }

    #[test]
    fn member_returns_false_for_missing_key() {
        let mut reg = new_registry();
        let owner = make_pid(1);
        let id = reg
            .new_table(atom("t"), default_opts(), owner.clone())
            .unwrap();
        let tid = id.to_term();
        let result = reg.member(&tid, &owner, int(99)).unwrap();
        assert_eq!(result, atom("false"));
    }

    // -----------------------------------------------------------------------
    // delete_key / delete_object
    // -----------------------------------------------------------------------

    #[test]
    fn delete_key_removes_entry() {
        let mut reg = new_registry();
        let owner = make_pid(1);
        let id = reg
            .new_table(atom("t"), default_opts(), owner.clone())
            .unwrap();
        let tid = id.to_term();
        reg.insert(&tid, &owner, tuple(vec![int(5), int(10)]))
            .unwrap();
        reg.delete_key(&tid, &owner, int(5)).unwrap();
        let result = reg.lookup(&tid, &owner, int(5)).unwrap();
        assert_eq!(result, Term::nil());
    }

    #[test]
    fn delete_object_removes_specific_entry() {
        let mut reg = new_registry();
        let owner = make_pid(1);
        let mut opts = default_opts();
        opts.table_type = TableType::Bag;
        let id = reg.new_table(atom("t"), opts, owner.clone()).unwrap();
        let tid = id.to_term();
        let obj1 = tuple(vec![int(1), int(10)]);
        let obj2 = tuple(vec![int(1), int(20)]);
        reg.insert(&tid, &owner, obj1.clone()).unwrap();
        reg.insert(&tid, &owner, obj2.clone()).unwrap();
        reg.delete_object(&tid, &owner, obj1.clone()).unwrap();
        let result_list = term_to_list(&reg.lookup(&tid, &owner, int(1)).unwrap()).unwrap();
        assert!(!result_list.contains(&obj1));
        assert!(result_list.contains(&obj2));
    }

    // -----------------------------------------------------------------------
    // first / next / last / prev
    // -----------------------------------------------------------------------

    #[test]
    fn first_on_ordered_set_returns_smallest_key() {
        let mut reg = new_registry();
        let owner = make_pid(1);
        let mut opts = default_opts();
        opts.table_type = TableType::OrderedSet;
        let id = reg.new_table(atom("t"), opts, owner.clone()).unwrap();
        let tid = id.to_term();
        reg.insert(&tid, &owner, tuple(vec![int(3), int(0)]))
            .unwrap();
        reg.insert(&tid, &owner, tuple(vec![int(1), int(0)]))
            .unwrap();
        reg.insert(&tid, &owner, tuple(vec![int(2), int(0)]))
            .unwrap();
        let first = reg.first(&tid, &owner).unwrap();
        assert_eq!(first, int(1));
    }

    #[test]
    fn first_on_empty_returns_end_of_table() {
        let mut reg = new_registry();
        let owner = make_pid(1);
        let id = reg
            .new_table(atom("t"), default_opts(), owner.clone())
            .unwrap();
        let tid = id.to_term();
        let first = reg.first(&tid, &owner).unwrap();
        assert_eq!(first, atom("$end_of_table"));
    }

    // -----------------------------------------------------------------------
    // first_lookup / last_lookup / next_lookup / prev_lookup (OTP 25+)
    // delete_all_objects/1
    //
    // Shapes pinned against OTP 29.0.5 (mise-pinned):
    //   ordered_set [{a,1},{b,2},{c,3}]
    //     first_lookup -> {a,[{a,1}]}; next_lookup(.,a) -> {b,[{b,2}]}
    //     last_lookup  -> {c,[{c,3}]}; prev_lookup(.,c) -> {b,[{b,2}]}
    //     next_lookup(.,c) -> '$end_of_table'; prev_lookup(.,a) -> '$end_of_table'
    //   set: same {Key,[Object]} shape (one object), order consistent
    //   bag [{a,1},{a,2}]: first_lookup -> {a,[{a,1},{a,2}]}
    //   delete_all_objects -> true; size 0; first_lookup -> '$end_of_table';
    //     insert still works (table survives)
    // -----------------------------------------------------------------------

    fn ordered_set_table(reg: &mut EtsRegistry, owner: &DreamPid) -> Term {
        let mut opts = default_opts();
        opts.table_type = TableType::OrderedSet;
        let id = reg.new_table(atom("os"), opts, owner.clone()).unwrap();
        id.to_term()
    }

    #[test]
    fn first_lookup_returns_key_and_object_list_ordered_set() {
        let mut reg = new_registry();
        let owner = make_pid(1);
        let tid = ordered_set_table(&mut reg, &owner);
        reg.insert(&tid, &owner, tuple(vec![atom("b"), int(2)]))
            .unwrap();
        reg.insert(&tid, &owner, tuple(vec![atom("a"), int(1)]))
            .unwrap();
        reg.insert(&tid, &owner, tuple(vec![atom("c"), int(3)]))
            .unwrap();

        // first_lookup -> {a, [{a,1}]}
        let fl = reg.first_lookup(&tid, &owner).unwrap();
        assert_eq!(
            fl,
            tuple(vec![
                atom("a"),
                list_term(vec![tuple(vec![atom("a"), int(1)])])
            ])
        );

        // next_lookup(., a) -> {b, [{b,2}]}
        let nl = reg.next_lookup(&tid, &owner, atom("a")).unwrap();
        assert_eq!(
            nl,
            tuple(vec![
                atom("b"),
                list_term(vec![tuple(vec![atom("b"), int(2)])])
            ])
        );

        // walking off the end -> '$end_of_table'
        let end = reg.next_lookup(&tid, &owner, atom("c")).unwrap();
        assert_eq!(end, atom("$end_of_table"));
    }

    #[test]
    fn last_lookup_and_prev_lookup_reverse_walk_ordered_set() {
        let mut reg = new_registry();
        let owner = make_pid(1);
        let tid = ordered_set_table(&mut reg, &owner);
        for (k, v) in [("a", 1), ("b", 2), ("c", 3)] {
            reg.insert(&tid, &owner, tuple(vec![atom(k), int(v)]))
                .unwrap();
        }

        // last_lookup -> {c, [{c,3}]}
        let ll = reg.last_lookup(&tid, &owner).unwrap();
        assert_eq!(
            ll,
            tuple(vec![
                atom("c"),
                list_term(vec![tuple(vec![atom("c"), int(3)])])
            ])
        );

        // prev_lookup(., c) -> {b, [{b,2}]}
        let pl = reg.prev_lookup(&tid, &owner, atom("c")).unwrap();
        assert_eq!(
            pl,
            tuple(vec![
                atom("b"),
                list_term(vec![tuple(vec![atom("b"), int(2)])])
            ])
        );

        // before the first key -> '$end_of_table'
        let end = reg.prev_lookup(&tid, &owner, atom("a")).unwrap();
        assert_eq!(end, atom("$end_of_table"));
    }

    #[test]
    fn first_lookup_on_empty_returns_end_of_table() {
        let mut reg = new_registry();
        let owner = make_pid(1);
        let tid = ordered_set_table(&mut reg, &owner);
        assert_eq!(
            reg.first_lookup(&tid, &owner).unwrap(),
            atom("$end_of_table")
        );
        assert_eq!(
            reg.last_lookup(&tid, &owner).unwrap(),
            atom("$end_of_table")
        );
    }

    #[test]
    fn first_lookup_on_set_returns_key_and_single_object_list() {
        let mut reg = new_registry();
        let owner = make_pid(1);
        // default_opts() is a `set` table.
        let id = reg
            .new_table(atom("s"), default_opts(), owner.clone())
            .unwrap();
        let tid = id.to_term();
        reg.insert(&tid, &owner, tuple(vec![atom("k"), int(42)]))
            .unwrap();

        // Even for set, the object is wrapped in a proper list.
        let fl = reg.first_lookup(&tid, &owner).unwrap();
        assert_eq!(
            fl,
            tuple(vec![
                atom("k"),
                list_term(vec![tuple(vec![atom("k"), int(42)])])
            ])
        );
    }

    #[test]
    fn first_lookup_on_bag_returns_all_objects_for_key() {
        let mut reg = new_registry();
        let owner = make_pid(1);
        let mut opts = default_opts();
        opts.table_type = TableType::Bag;
        let id = reg.new_table(atom("b"), opts, owner.clone()).unwrap();
        let tid = id.to_term();
        reg.insert(&tid, &owner, tuple(vec![atom("a"), int(1)]))
            .unwrap();
        reg.insert(&tid, &owner, tuple(vec![atom("a"), int(2)]))
            .unwrap();

        // bag: both objects for key `a` in one list.
        let fl = reg.first_lookup(&tid, &owner).unwrap();
        assert_eq!(
            fl,
            tuple(vec![
                atom("a"),
                list_term(vec![
                    tuple(vec![atom("a"), int(1)]),
                    tuple(vec![atom("a"), int(2)]),
                ])
            ])
        );
    }

    #[test]
    fn first_lookup_missing_table_is_badarg() {
        let reg = new_registry();
        let owner = make_pid(1);
        let bogus = TableId(999).to_term();
        assert!(reg.first_lookup(&bogus, &owner).is_err());
        assert!(reg.last_lookup(&bogus, &owner).is_err());
        assert!(reg.next_lookup(&bogus, &owner, atom("a")).is_err());
        assert!(reg.prev_lookup(&bogus, &owner, atom("a")).is_err());
    }

    #[test]
    fn delete_all_objects_clears_table_but_keeps_it() {
        let mut reg = new_registry();
        let owner = make_pid(1);
        let tid = ordered_set_table(&mut reg, &owner);
        for (k, v) in [("a", 1), ("b", 2), ("c", 3)] {
            reg.insert(&tid, &owner, tuple(vec![atom(k), int(v)]))
                .unwrap();
        }
        assert_eq!(reg.item_count_of(&tid), Some(3));

        // returns the atom `true`
        let r = reg.delete_all_objects(&tid, &owner).unwrap();
        assert_eq!(r, atom("true"));

        // emptied: size 0, first -> '$end_of_table'
        assert_eq!(reg.item_count_of(&tid), Some(0));
        assert_eq!(reg.first(&tid, &owner).unwrap(), atom("$end_of_table"));
        assert_eq!(
            reg.first_lookup(&tid, &owner).unwrap(),
            atom("$end_of_table")
        );

        // table still exists: a fresh insert works and is visible
        reg.insert(&tid, &owner, tuple(vec![atom("z"), int(9)]))
            .unwrap();
        assert_eq!(reg.item_count_of(&tid), Some(1));
        assert_eq!(
            reg.first_lookup(&tid, &owner).unwrap(),
            tuple(vec![
                atom("z"),
                list_term(vec![tuple(vec![atom("z"), int(9)])])
            ])
        );
    }

    #[test]
    fn delete_all_objects_missing_table_is_badarg() {
        let reg = new_registry();
        let owner = make_pid(1);
        let bogus = TableId(999).to_term();
        assert!(reg.delete_all_objects(&bogus, &owner).is_err());
    }

    #[test]
    fn internal_delete_all_counts_objects_and_preserves_continuation_holder() {
        let mut reg = new_registry();
        let owner = make_pid(1);
        let mut opts = default_opts();
        opts.table_type = TableType::DuplicateBag;
        opts.read_concurrency = true;
        let id = reg.new_table(atom("d"), opts, owner.clone()).unwrap();
        let tid = id.to_term();
        for object in [
            tuple(vec![atom("a"), int(1)]),
            tuple(vec![atom("a"), int(1)]),
            tuple(vec![atom("b"), int(2)]),
        ] {
            reg.insert(&tid, &owner, object).unwrap();
        }

        let holder = atom("continuation_holder");
        assert_eq!(
            reg.internal_delete_all(&tid, &owner, &holder).unwrap(),
            holder
        );
        assert_eq!(reg.item_count_of(&tid), Some(3));

        assert_eq!(
            reg.internal_delete_all(&tid, &owner, &atom("undefined"))
                .unwrap(),
            int(3)
        );
        assert_eq!(reg.item_count_of(&tid), Some(0));
    }

    // -----------------------------------------------------------------------
    // tab2list
    // -----------------------------------------------------------------------

    #[test]
    fn tab2list_returns_all_inserted_objects() {
        let mut reg = new_registry();
        let owner = make_pid(1);
        let id = reg
            .new_table(atom("t"), default_opts(), owner.clone())
            .unwrap();
        let tid = id.to_term();
        reg.insert(&tid, &owner, tuple(vec![int(1), int(10)]))
            .unwrap();
        reg.insert(&tid, &owner, tuple(vec![int(2), int(20)]))
            .unwrap();
        let all = reg.tab2list(&tid, &owner).unwrap();
        let list = term_to_list(&all).unwrap();
        assert_eq!(list.len(), 2);
    }

    // -----------------------------------------------------------------------
    // select
    // -----------------------------------------------------------------------

    #[test]
    fn select_with_match_all_returns_all_objects() {
        let mut reg = new_registry();
        let owner = make_pid(1);
        let id = reg
            .new_table(atom("t"), default_opts(), owner.clone())
            .unwrap();
        let tid = id.to_term();
        reg.insert(&tid, &owner, tuple(vec![int(1), int(10)]))
            .unwrap();
        reg.insert(&tid, &owner, tuple(vec![int(2), int(20)]))
            .unwrap();
        // Match spec: [{{'_','_'}, [], '$_'}] -- match all 2-tuples, return object.
        let head = tuple(vec![atom("_"), atom("_")]);
        let clause = tuple(vec![head, Term::nil(), list_term(vec![atom("$_")])]);
        let spec = list_term(vec![clause]);
        let result = reg.select(&tid, &owner, &spec).unwrap();
        let list = term_to_list(&result).unwrap();
        assert_eq!(list.len(), 2);
    }

    #[test]
    fn select_with_key_guard_filters_correctly() {
        let mut reg = new_registry();
        let owner = make_pid(1);
        let id = reg
            .new_table(atom("t"), default_opts(), owner.clone())
            .unwrap();
        let tid = id.to_term();
        for i in 1i64..=5 {
            reg.insert(&tid, &owner, tuple(vec![int(i), int(i * 10)]))
                .unwrap();
        }
        // Match spec: [{{'$1','_'}, [{'>', '$1', 3}], '$_'}] -- key > 3.
        let head = tuple(vec![atom("$1"), atom("_")]);
        let guard = tuple(vec![atom(">"), atom("$1"), int(3)]);
        let clause = tuple(vec![
            head,
            list_term(vec![guard]),
            list_term(vec![atom("$_")]),
        ]);
        let spec = list_term(vec![clause]);
        let result = reg.select(&tid, &owner, &spec).unwrap();
        let list = term_to_list(&result).unwrap();
        assert_eq!(list.len(), 2); // keys 4 and 5
    }

    // -----------------------------------------------------------------------
    // Bound-key fast path (arc D): a spec that pins the key position to a
    // literal must take the keyed lookup AND return exactly what a full scan
    // would. These pin the equivalence; the fast path is only an optimisation.
    // -----------------------------------------------------------------------

    /// `bound_key` detects a literal key position and rejects var/wildcard keys.
    #[test]
    fn bound_key_detection() {
        use crate::match_spec::compile_match_spec;
        let key_lit = |k: Term, keypos: usize| {
            let head = tuple(vec![k, atom("$1")]);
            let clause = tuple(vec![head, Term::nil(), list_term(vec![atom("$_")])]);
            compile_match_spec(&list_term(vec![clause]))
                .unwrap()
                .bound_key(keypos)
        };
        assert_eq!(key_lit(int(7), 1), Some(int(7)), "literal key -> fast path");
        assert_eq!(key_lit(atom("$1"), 1), None, "variable key -> full scan");
        assert_eq!(key_lit(atom("_"), 1), None, "wildcard key -> full scan");
        // keypos 2: the SECOND element is the literal.
        let head2 = tuple(vec![atom("$1"), int(9)]);
        let clause2 = tuple(vec![head2, Term::nil(), list_term(vec![atom("$_")])]);
        let ms2 = compile_match_spec(&list_term(vec![clause2])).unwrap();
        assert_eq!(ms2.bound_key(2), Some(int(9)), "literal at keypos 2");
        assert_eq!(ms2.bound_key(1), None, "var at keypos 1 -> full scan");
        // Two clauses binding DIFFERENT keys cannot single-lookup.
        let c_a = tuple(vec![
            tuple(vec![int(1), atom("$1")]),
            Term::nil(),
            list_term(vec![atom("$_")]),
        ]);
        let c_b = tuple(vec![
            tuple(vec![int(2), atom("$1")]),
            Term::nil(),
            list_term(vec![atom("$_")]),
        ]);
        let ms_multi = compile_match_spec(&list_term(vec![c_a, c_b])).unwrap();
        assert_eq!(ms_multi.bound_key(1), None, "different keys -> full scan");
    }

    // -----------------------------------------------------------------------
    // ordered_set key-RANGE fast path (arc D): guards bounding the key var ->
    // a BTree range scan. These pin EXACT-MATCH equivalence (the range is only
    // an optimisation; the spec still filters), incl. open-ended ranges, the
    // is_integer/4 range form, and the hash-table fall-through.
    // -----------------------------------------------------------------------

    fn ordered_opts() -> TableOptions {
        let mut o = default_opts();
        o.table_type = TableType::OrderedSet;
        o
    }

    /// `key_range` detects the bounded-key guards and rejects unbounded/var-only.
    #[test]
    fn key_range_detection() {
        use crate::match_spec::compile_match_spec;
        use std::ops::Bound;
        let ms = |guards: Vec<Term>| {
            let head = tuple(vec![atom("$1"), atom("$2")]);
            let clause = tuple(vec![head, list_term(guards), list_term(vec![atom("$_")])]);
            compile_match_spec(&list_term(vec![clause])).unwrap()
        };
        // 3 <= key <= 7
        let r = ms(vec![
            tuple(vec![atom(">="), atom("$1"), int(3)]),
            tuple(vec![atom("=<"), atom("$1"), int(7)]),
        ])
        .key_range(1);
        assert_eq!(r, Some((Bound::Included(int(3)), Bound::Included(int(7)))));
        // key > 7 (open upper)
        let r = ms(vec![tuple(vec![atom(">"), atom("$1"), int(7)])]).key_range(1);
        assert_eq!(r, Some((Bound::Excluded(int(7)), Bound::Unbounded)));
        // reversed: 7 >= key  <=>  key =< 7
        let r = ms(vec![tuple(vec![atom(">="), int(7), atom("$1")])]).key_range(1);
        assert_eq!(r, Some((Bound::Unbounded, Bound::Included(int(7)))));
        // no key guard -> None
        assert_eq!(ms(vec![]).key_range(1), None);
        // a guard on a NON-key var -> None
        assert_eq!(
            ms(vec![tuple(vec![atom(">="), atom("$2"), int(3)])]).key_range(1),
            None
        );
    }

    /// On an ordered_set, a range select returns exactly the in-range matches.
    #[test]
    fn select_key_range_ordered_set() {
        let mut reg = new_registry();
        let owner = make_pid(1);
        let id = reg
            .new_table(atom("t"), ordered_opts(), owner.clone())
            .unwrap();
        let tid = id.to_term();
        for i in 1i64..=10 {
            reg.insert(&tid, &owner, tuple(vec![int(i), int(i * 10)]))
                .unwrap();
        }
        let range_select = |reg: &EtsRegistry, guards: Vec<Term>| -> Vec<Term> {
            let head = tuple(vec![atom("$1"), atom("$2")]);
            let clause = tuple(vec![head, list_term(guards), list_term(vec![atom("$_")])]);
            let spec = list_term(vec![clause]);
            term_to_list(&reg.select(&tid, &owner, &spec).unwrap()).unwrap()
        };
        // 3 <= key <= 7 -> keys 3,4,5,6,7
        let r = range_select(
            &reg,
            vec![
                tuple(vec![atom(">="), atom("$1"), int(3)]),
                tuple(vec![atom("=<"), atom("$1"), int(7)]),
            ],
        );
        assert_eq!(r.len(), 5);
        assert_eq!(r[0], tuple(vec![int(3), int(30)]));
        assert_eq!(r[4], tuple(vec![int(7), int(70)]));
        // key > 7 -> 8,9,10 (open upper)
        let r = range_select(&reg, vec![tuple(vec![atom(">"), atom("$1"), int(7)])]);
        assert_eq!(r.len(), 3);
        // {is_integer,'$1',2,4} -> 2,3,4
        let r = range_select(
            &reg,
            vec![tuple(vec![atom("is_integer"), atom("$1"), int(2), int(4)])],
        );
        assert_eq!(r.len(), 3);
    }

    /// On a HASH table the same range spec falls through to the full scan
    /// (range_objects returns None) and still returns the correct rows.
    #[test]
    fn select_key_range_hash_table_falls_back() {
        let mut reg = new_registry();
        let owner = make_pid(1);
        let id = reg
            .new_table(atom("t"), default_opts(), owner.clone())
            .unwrap(); // set (hash)
        let tid = id.to_term();
        for i in 1i64..=10 {
            reg.insert(&tid, &owner, tuple(vec![int(i), int(i * 10)]))
                .unwrap();
        }
        let head = tuple(vec![atom("$1"), atom("$2")]);
        let guards = vec![
            tuple(vec![atom(">="), atom("$1"), int(3)]),
            tuple(vec![atom("=<"), atom("$1"), int(7)]),
        ];
        let clause = tuple(vec![head, list_term(guards), list_term(vec![atom("$_")])]);
        let spec = list_term(vec![clause]);
        let r = term_to_list(&reg.select(&tid, &owner, &spec).unwrap()).unwrap();
        assert_eq!(r.len(), 5, "hash table range query still returns keys 3..7");
    }

    /// The paginated `select/3` and `select_reverse/3` keyed fast paths yield
    /// exactly what the non-paginated `select/2` does -- narrowing the candidate
    /// source (BTree range / bound-key lookup) must not change the matched set,
    /// only the work done to reach it. Drains every page and compares.
    #[test]
    fn select3_keyed_fast_path_matches_full_scan() {
        let mut reg = new_registry();
        let owner = make_pid(1);
        let id = reg
            .new_table(atom("t"), ordered_opts(), owner.clone())
            .unwrap();
        let tid = id.to_term();
        for i in 1i64..=10 {
            reg.insert(&tid, &owner, tuple(vec![int(i), int(i * 10)]))
                .unwrap();
        }
        // 3 <= key <= 7 -> range fast path engages.
        let head = tuple(vec![atom("$1"), atom("$2")]);
        let guards = vec![
            tuple(vec![atom(">="), atom("$1"), int(3)]),
            tuple(vec![atom("=<"), atom("$1"), int(7)]),
        ];
        let spec = list_term(vec![tuple(vec![
            head,
            list_term(guards),
            list_term(vec![atom("$_")]),
        ])]);

        // Oracle: the non-paginated select/2 result (itself keyed fast-pathed).
        let oracle = term_to_list(&reg.select(&tid, &owner, &spec).unwrap()).unwrap();
        assert_eq!(oracle.len(), 5, "keys 3..7 -> 5 rows");

        // Drain select/3 in pages of 2 and concatenate.
        let drain = |first: Term| -> Vec<Term> {
            let mut out = Vec::new();
            let mut cur = first;
            loop {
                if matches!(cur.view(), ReprView::Atom(a) if a.atom().as_str() == "$end_of_table") {
                    break;
                }
                let ReprView::Tuple(pair) = cur.view() else {
                    panic!("paginated select must return {{Results, Cont}}, got {cur:?}");
                };
                out.extend(term_to_list(&pair[0]).unwrap());
                let cont = pair[1].clone();
                cur = reg.select_continue(&cont).unwrap();
            }
            out
        };

        let paged = drain(reg.select3(&tid, &owner, &spec, &Term::int(2)).unwrap());
        assert_eq!(paged, oracle, "select/3 keyed pages must equal select/2");

        // select_reverse/3 over the same range: same multiset, reversed order.
        let paged_rev = drain(
            reg.select_reverse3(&tid, &owner, &spec, &Term::int(2))
                .unwrap(),
        );
        let mut expect_rev = oracle.clone();
        expect_rev.reverse();
        assert_eq!(
            paged_rev, expect_rev,
            "select_reverse/3 keyed pages must be the reverse of select/2"
        );
    }

    /// `select_replace` honours the bound-key fast path: a key-pinned spec
    /// replaces only the matching bucket (not the whole table), and an absent
    /// key replaces nothing.
    #[test]
    fn select_replace_bound_key() {
        let mut reg = new_registry();
        let owner = make_pid(1);
        let id = reg
            .new_table(atom("t"), default_opts(), owner.clone())
            .unwrap();
        let tid = id.to_term();
        for i in 1i64..=5 {
            reg.insert(&tid, &owner, tuple(vec![int(i), int(i * 10)]))
                .unwrap();
        }
        // [{{2,'$1'}, [], [{{2,999}}]}] -- match key 2, replace with {2,999}.
        // `{{2,999}}` is the match-spec tuple-construction escape (key preserved).
        let head = tuple(vec![int(2), atom("$1")]);
        let body = list_term(vec![tuple(vec![tuple(vec![int(2), int(999)])])]);
        let clause = tuple(vec![head, Term::nil(), body]);
        let spec = list_term(vec![clause]);
        assert_eq!(
            reg.select_replace(&tid, &owner, &spec).unwrap(),
            int(1),
            "exactly the one key-2 object replaced"
        );
        let k2 = term_to_list(&reg.lookup(&tid, &owner, int(2)).unwrap()).unwrap();
        assert_eq!(
            k2,
            vec![tuple(vec![int(2), int(999)])],
            "key 2 -> {{2,999}}"
        );
        // Other keys untouched.
        let k3 = term_to_list(&reg.lookup(&tid, &owner, int(3)).unwrap()).unwrap();
        assert_eq!(k3, vec![tuple(vec![int(3), int(30)])]);

        // Absent key replaces nothing.
        let head_absent = tuple(vec![int(99), atom("$1")]);
        let body_absent = list_term(vec![tuple(vec![tuple(vec![int(99), int(0)])])]);
        let spec_absent = list_term(vec![tuple(vec![head_absent, Term::nil(), body_absent])]);
        assert_eq!(
            reg.select_replace(&tid, &owner, &spec_absent).unwrap(),
            int(0)
        );
    }

    /// `{const, T}` resumes `db_match_eq_body` with any term shape, while the
    /// one-element tuple-construction form remains tuple-only.
    ///
    /// OTP source: `erl_db_util.c::db_match_eq_body`. The `{const, term()}` arm
    /// sets `const_mode` and loops back through the normal term switch. The
    /// `{{tuple()}}` arm unwraps only when its sole element is itself a tuple.
    #[test]
    fn select_replace_const_wrapper_matches_otp_term_shapes() {
        let wrap_const = |value: &Term| tuple(vec![atom("const"), value.clone()]);
        let values = [
            int(42),
            atom("key"),
            Term::binary(vec![1, 2, 3]),
            Term::bitstring(std::sync::Arc::from([0b1010_0000].as_slice()), 0, 3),
            Term::nil(),
            list_term(vec![atom("a"), atom("b")]),
            Term::cons(atom("head"), atom("tail")),
            tuple(vec![atom("tuple"), int(7)]),
            tuple(vec![atom("const"), int(42)]),
        ];
        for value in values {
            assert!(
                match_eq_body(&value, &wrap_const(&value), false),
                "{{const, T}} must resume comparison for {value:?}"
            );
        }

        let map = Term::map_from_pairs(vec![(atom("a"), int(1))]);
        assert!(
            !match_eq_body(&map, &wrap_const(&map), false),
            "a map head may match unknown extra pairs"
        );

        let scalar = int(42);
        assert!(
            !match_eq_body(&scalar, &wrap_const(&wrap_const(&scalar)), false),
            "a wrapper reached in const mode is literal, not reinterpreted"
        );

        let tuple_value = tuple(vec![int(42)]);
        assert!(match_eq_body(
            &tuple_value,
            &tuple(vec![tuple_value.clone()]),
            false
        ));
        assert!(
            !match_eq_body(&scalar, &tuple(vec![scalar.clone()]), false),
            "the one-element construction arm requires a tuple payload"
        );

        let match_key = tuple(vec![int(42), atom("$1")]);
        let body_key = tuple(vec![tuple(vec![wrap_const(&int(42)), atom("$1")])]);
        assert!(
            match_eq_body(&match_key, &body_key, false),
            "const mode must be restored before a sibling variable"
        );
    }

    /// The canonical scalar example is valid on an empty set, while a changed
    /// constant key remains `badarg`.
    #[test]
    fn select_replace_accepts_const_wrapped_scalar_key() {
        let mut reg = new_registry();
        let owner = make_pid(1);
        let tid = reg
            .new_table(atom("const_scalar"), default_opts(), owner.clone())
            .unwrap()
            .to_term();
        let spec = |replacement_key: i64| {
            let head = tuple(vec![int(42), atom("$1")]);
            let replacement = tuple(vec![
                tuple(vec![atom("const"), int(replacement_key)]),
                atom("$1"),
            ]);
            list_term(vec![tuple(vec![
                head,
                Term::nil(),
                list_term(vec![tuple(vec![replacement])]),
            ])])
        };

        assert_eq!(reg.select_replace(&tid, &owner, &spec(42)).unwrap(), int(0));
        assert_eq!(
            reg.select_replace(&tid, &owner, &spec(43)),
            Err(EtsError::BadArg)
        );
    }

    /// A keyed select returns exactly the matching object -- same as a full
    /// scan -- and an absent key returns the empty list.
    #[test]
    fn select_bound_key_set_matches_full_scan() {
        let mut reg = new_registry();
        let owner = make_pid(1);
        let id = reg
            .new_table(atom("t"), default_opts(), owner.clone())
            .unwrap();
        let tid = id.to_term();
        for i in 1i64..=5 {
            reg.insert(&tid, &owner, tuple(vec![int(i), int(i * 10)]))
                .unwrap();
        }
        // Keyed: [{{3,'$1'}, [], '$_'}] -- only key 3.
        let head = tuple(vec![int(3), atom("$1")]);
        let clause = tuple(vec![head, Term::nil(), list_term(vec![atom("$_")])]);
        let spec = list_term(vec![clause]);
        let result = reg.select(&tid, &owner, &spec).unwrap();
        let list = term_to_list(&result).unwrap();
        assert_eq!(list.len(), 1, "exactly the one object under key 3");
        assert_eq!(list[0], tuple(vec![int(3), int(30)]));

        // Absent key -> [].
        let head_absent = tuple(vec![int(99), atom("$1")]);
        let clause_absent = tuple(vec![head_absent, Term::nil(), list_term(vec![atom("$_")])]);
        let spec_absent = list_term(vec![clause_absent]);
        let result_absent = reg.select(&tid, &owner, &spec_absent).unwrap();
        assert_eq!(term_to_list(&result_absent).unwrap().len(), 0);
    }

    /// On a bag, a keyed select returns ALL objects under that key (the lookup
    /// bucket is the complete candidate set).
    #[test]
    fn select_bound_key_bag_returns_all_for_key() {
        let mut reg = new_registry();
        let owner = make_pid(1);
        let mut opts = default_opts();
        opts.table_type = TableType::Bag;
        let id = reg.new_table(atom("t"), opts, owner.clone()).unwrap();
        let tid = id.to_term();
        reg.insert(&tid, &owner, tuple(vec![int(1), int(10)]))
            .unwrap();
        reg.insert(&tid, &owner, tuple(vec![int(1), int(11)]))
            .unwrap();
        reg.insert(&tid, &owner, tuple(vec![int(2), int(20)]))
            .unwrap();
        // Keyed: [{{1,'$1'}, [], '$_'}] -- both objects under key 1.
        let head = tuple(vec![int(1), atom("$1")]);
        let clause = tuple(vec![head, Term::nil(), list_term(vec![atom("$_")])]);
        let spec = list_term(vec![clause]);
        let result = reg.select(&tid, &owner, &spec).unwrap();
        assert_eq!(
            term_to_list(&result).unwrap().len(),
            2,
            "both key-1 objects"
        );
    }

    /// A guard in a keyed spec still filters the candidates -- the fast path
    /// only narrows the candidate SET, it does not skip the guard/body.
    #[test]
    fn select_bound_key_guard_still_applies() {
        let mut reg = new_registry();
        let owner = make_pid(1);
        let id = reg
            .new_table(atom("t"), default_opts(), owner.clone())
            .unwrap();
        let tid = id.to_term();
        reg.insert(&tid, &owner, tuple(vec![int(3), int(30)]))
            .unwrap();
        // Keyed key 3, but guard demands value > 100 -> rejected -> [].
        let head = tuple(vec![int(3), atom("$1")]);
        let guard = tuple(vec![atom(">"), atom("$1"), int(100)]);
        let clause = tuple(vec![
            head,
            list_term(vec![guard]),
            list_term(vec![atom("$_")]),
        ]);
        let spec = list_term(vec![clause]);
        let result = reg.select(&tid, &owner, &spec).unwrap();
        assert_eq!(term_to_list(&result).unwrap().len(), 0, "guard rejects");
    }

    /// `select_count` honours the bound-key fast path and counts only the
    /// matching bucket.
    #[test]
    fn select_count_bound_key() {
        let mut reg = new_registry();
        let owner = make_pid(1);
        let id = reg
            .new_table(atom("t"), default_opts(), owner.clone())
            .unwrap();
        let tid = id.to_term();
        for i in 1i64..=5 {
            reg.insert(&tid, &owner, tuple(vec![int(i), int(i * 10)]))
                .unwrap();
        }
        // Keyed key 3, body `true` -> count 1; absent key -> 0.
        let mk = |k: i64| {
            let head = tuple(vec![int(k), atom("$1")]);
            let clause = tuple(vec![head, Term::nil(), list_term(vec![atom("true")])]);
            list_term(vec![clause])
        };
        assert_eq!(reg.select_count(&tid, &owner, &mk(3)).unwrap(), int(1));
        assert_eq!(reg.select_count(&tid, &owner, &mk(99)).unwrap(), int(0));
    }

    /// `select_reverse` honours the bound-key fast path; a single-key bucket on
    /// a set yields exactly that object.
    #[test]
    fn select_reverse_bound_key() {
        let mut reg = new_registry();
        let owner = make_pid(1);
        let id = reg
            .new_table(atom("t"), default_opts(), owner.clone())
            .unwrap();
        let tid = id.to_term();
        for i in 1i64..=5 {
            reg.insert(&tid, &owner, tuple(vec![int(i), int(i * 10)]))
                .unwrap();
        }
        let head = tuple(vec![int(4), atom("$1")]);
        let clause = tuple(vec![head, Term::nil(), list_term(vec![atom("$_")])]);
        let spec = list_term(vec![clause]);
        let result = reg.select_reverse(&tid, &owner, &spec).unwrap();
        let list = term_to_list(&result).unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0], tuple(vec![int(4), int(40)]));
    }

    /// `select_delete` honours the bound-key fast path: it removes only the
    /// matching bucket, leaves other keys intact, and prunes the emptied key.
    #[test]
    fn select_delete_bound_key() {
        let mut reg = new_registry();
        let owner = make_pid(1);
        let id = reg
            .new_table(atom("t"), default_opts(), owner.clone())
            .unwrap();
        let tid = id.to_term();
        for i in 1i64..=5 {
            reg.insert(&tid, &owner, tuple(vec![int(i), int(i * 10)]))
                .unwrap();
        }
        // Keyed delete of key 3, body [true].
        let head = tuple(vec![int(3), atom("$1")]);
        let clause = tuple(vec![head, Term::nil(), list_term(vec![atom("true")])]);
        let spec = list_term(vec![clause]);
        assert_eq!(
            reg.select_delete(&tid, &owner, &spec).unwrap(),
            int(1),
            "exactly one object (key 3) deleted"
        );
        // Key 3 gone, the other four remain (and the emptied key is pruned).
        let k3 = reg.lookup(&tid, &owner, int(3)).unwrap();
        assert!(term_to_list(&k3).unwrap().is_empty(), "key 3 deleted");
        assert_eq!(reg.item_count_of(&tid), Some(4));

        // Absent key -> deletes nothing.
        let head_absent = tuple(vec![int(99), atom("$1")]);
        let clause_absent = tuple(vec![
            head_absent,
            Term::nil(),
            list_term(vec![atom("true")]),
        ]);
        let spec_absent = list_term(vec![clause_absent]);
        assert_eq!(
            reg.select_delete(&tid, &owner, &spec_absent).unwrap(),
            int(0)
        );
        assert_eq!(reg.item_count_of(&tid), Some(4));
    }

    /// `match_object/2` builds a `[{Pattern,[],'$_'}]` spec and delegates to
    /// `select`, so a literal-key pattern rides the bound-key fast path.
    #[test]
    fn match_object_bound_key_via_select() {
        let mut reg = new_registry();
        let owner = make_pid(1);
        let id = reg
            .new_table(atom("t"), default_opts(), owner.clone())
            .unwrap();
        let tid = id.to_term();
        for i in 1i64..=5 {
            reg.insert(&tid, &owner, tuple(vec![int(i), int(i * 10)]))
                .unwrap();
        }
        // Pattern {2, '$1'} -- literal key 2.
        let pattern = tuple(vec![int(2), atom("$1")]);
        let result = reg.match_object(&tid, &owner, &pattern).unwrap();
        let list = term_to_list(&result).unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0], tuple(vec![int(2), int(20)]));
    }

    // -----------------------------------------------------------------------
    // safe_fixtable/2 storage retention
    //
    // While a hash-backed table is fixed, an erase retains the entry's slot so
    // no live key changes position mid-traversal (`Table::hash_tombstones_
    // deletes`). Those slots are storage: if the last fix released did not give
    // them back, a long-lived table that is repeatedly fixed and emptied would
    // grow without bound while reporting `ets:info(T, size)` of 0. The
    // difference between the retained-slot count and the reported size is not
    // observable from Erlang -- OTP's `db_free_fixations` runs below the BIF
    // surface -- so these assert on the backend directly rather than through a
    // differential.
    // -----------------------------------------------------------------------

    /// A public `set` named `name`, prefilled `{K, K}` for `K` in `1..=count`.
    fn filled_set(reg: &mut EtsRegistry, owner: &DreamPid, name: &str, count: i64) -> Term {
        let mut opts = default_opts();
        opts.access = AccessMode::Public;
        let tid = reg
            .new_table(atom(name), opts, owner.clone())
            .unwrap()
            .to_term();
        for k in 1..=count {
            reg.insert(&tid, owner, tuple(vec![int(k), int(k)]))
                .unwrap();
        }
        tid
    }

    #[test]
    fn unfixing_releases_the_storage_the_fix_retained() {
        let mut reg = new_registry();
        let owner = make_pid(1);
        let tid = filled_set(&mut reg, &owner, "fix_compact", 100);

        reg.safe_fixtable(&tid, &owner, &atom("true")).unwrap();
        for k in 1i64..=100 {
            reg.delete_key(&tid, &owner, int(k)).unwrap();
        }
        let arc = reg.resolve(&tid).unwrap();
        assert_eq!(
            arc.hash_storage_len(),
            100,
            "a fix must retain every erased slot"
        );
        assert_eq!(arc.item_count(), 0, "but report none of them as objects");

        reg.safe_fixtable(&tid, &owner, &atom("false")).unwrap();
        assert_eq!(
            arc.hash_storage_len(),
            0,
            "the last unfix must release the retained slots"
        );
    }

    #[test]
    fn an_inner_unfix_does_not_release_slots_an_outer_fix_still_holds() {
        let mut reg = new_registry();
        let owner = make_pid(1);
        let other = make_pid(2);
        let tid = filled_set(&mut reg, &owner, "fix_nested", 10);

        reg.safe_fixtable(&tid, &owner, &atom("true")).unwrap();
        reg.safe_fixtable(&tid, &other, &atom("true")).unwrap();
        reg.delete_key(&tid, &owner, int(1)).unwrap();
        let arc = reg.resolve(&tid).unwrap();
        assert_eq!(arc.hash_storage_len(), 10);

        // One holder releases; the other's traversal is still in progress.
        reg.safe_fixtable(&tid, &owner, &atom("false")).unwrap();
        assert_eq!(
            arc.hash_storage_len(),
            10,
            "a fix still held must keep the slots retained"
        );

        reg.safe_fixtable(&tid, &other, &atom("false")).unwrap();
        assert_eq!(arc.hash_storage_len(), 9);
    }

    #[test]
    fn a_fix_holders_exit_releases_the_storage_its_fix_retained() {
        let mut reg = new_registry();
        let owner = make_pid(1);
        let fixer = make_pid(2);
        let tid = filled_set(&mut reg, &owner, "fix_exit", 100);

        reg.safe_fixtable(&tid, &fixer, &atom("true")).unwrap();
        for k in 1i64..=100 {
            reg.delete_key(&tid, &owner, int(k)).unwrap();
        }
        let arc = reg.resolve(&tid).unwrap();
        assert_eq!(arc.hash_storage_len(), 100);

        reg.handle_owner_exit(&fixer);
        assert_eq!(
            arc.hash_storage_len(),
            0,
            "a fix holder's exit must release the slots its fix retained"
        );
    }

    // -----------------------------------------------------------------------
    // give_away
    // -----------------------------------------------------------------------

    #[test]
    fn give_away_transfers_ownership() {
        let mut reg = new_registry();
        let owner = make_pid(1);
        let new_owner = make_pid(2);
        let fixer = make_pid(3);
        let mut opts = default_opts();
        opts.access = AccessMode::Public;
        let id = reg.new_table(atom("t"), opts, owner.clone()).unwrap();
        let tid = id.to_term();
        reg.safe_fixtable(&tid, &fixer, &atom("true")).unwrap();
        let msg = reg
            .give_away(&tid, &owner, new_owner.clone(), atom("gift"))
            .unwrap();
        // Message should be {'ETS-TRANSFER', Tid, FromPid, gift}.
        let ReprView::Tuple(elems) = msg.view() else {
            panic!("expected tuple")
        };
        assert_eq!(elems.len(), 4);
        // Verify ownership changed.
        let arc = reg.get_by_id(id).unwrap();
        let t = &*arc;
        assert_eq!(*t.owner.read().unwrap(), new_owner);
        assert!(
            table_is_fixed(&reg, id, &new_owner),
            "ownership transfer must preserve another process's fixation"
        );
        assert_eq!(
            reg.fixed_tables_by_pid.lock().unwrap().get(&fixer).cloned(),
            Some(vec![id])
        );
        reg.handle_owner_exit(&fixer);
        assert!(!table_is_fixed(&reg, id, &new_owner));
        assert_eq!(*t.owner.read().unwrap(), new_owner);
    }

    #[test]
    fn give_away_by_non_owner_returns_not_owner() {
        let mut reg = new_registry();
        let owner = make_pid(1);
        let other = make_pid(2);
        let id = reg
            .new_table(atom("t"), default_opts(), owner.clone())
            .unwrap();
        let tid = id.to_term();
        let result = reg.give_away(&tid, &other, make_pid(3), atom("data"));
        // OTP `ets_give_away_3`: non-owner caller -> cause `not_owner`
        // (distinct from the generic `access` cause).
        assert_eq!(result, Err(EtsError::NotOwner));
    }

    // -----------------------------------------------------------------------
    // handle_owner_exit: destroy on no heir
    // -----------------------------------------------------------------------

    #[test]
    fn handle_owner_exit_destroys_table_when_no_heir() {
        let mut reg = new_registry();
        let owner = make_pid(1);
        let id = reg
            .new_table(atom("t"), default_opts(), owner.clone())
            .unwrap();
        let transfers = reg.handle_owner_exit(&owner);
        assert!(transfers.is_empty());
        assert!(reg.get_by_id(id).is_none());
    }

    // -----------------------------------------------------------------------
    // handle_owner_exit: transfer to heir
    // -----------------------------------------------------------------------

    #[test]
    fn handle_owner_exit_transfers_to_heir() {
        let mut reg = new_registry();
        let owner = make_pid(1);
        let heir_pid = make_pid(2);
        let mut opts = default_opts();
        opts.heir = HeirConfig::Pid {
            pid: reg.local_pid(&heir_pid).unwrap(),
            data: Some(Stored::detach(&atom("my_data"))),
        };
        let id = reg.new_table(atom("t"), opts, owner.clone()).unwrap();
        reg.safe_fixtable(&id.to_term(), &owner, &atom("true"))
            .unwrap();
        reg.safe_fixtable(&id.to_term(), &owner, &atom("true"))
            .unwrap();
        let transfers = reg.handle_owner_exit(&owner);
        assert_eq!(transfers.len(), 1);
        let (new_owner, msg) = &transfers[0];
        assert_eq!(*new_owner, heir_pid);
        // Message: {'ETS-TRANSFER', Tid, FromPid, 'my_data'}
        let ReprView::Tuple(elems) = msg.view() else {
            panic!("expected tuple")
        };
        assert_eq!(elems.len(), 4);
        // Table should still exist, now owned by heir.
        let arc = reg.get_by_id(id).unwrap();
        let t = &*arc;
        assert_eq!(*t.owner.read().unwrap(), heir_pid);
        assert!(
            !table_is_fixed(&reg, id, &heir_pid),
            "owner exit must clear every repeated fix before transferring the table"
        );
        assert!(
            !reg.fixed_tables_by_pid.lock().unwrap().contains_key(&owner),
            "the exiting owner must not remain in the sparse fixation index"
        );
    }

    #[test]
    fn handle_owner_exit_two_element_heir_transfers_silently() {
        let mut reg = new_registry();
        let owner = make_pid(1);
        let heir_pid = make_pid(2);
        let mut opts = default_opts();
        opts.heir = HeirConfig::Pid {
            pid: reg.local_pid(&heir_pid).unwrap(),
            data: None,
        };
        let id = reg.new_table(atom("t"), opts, owner.clone()).unwrap();

        assert!(
            reg.handle_owner_exit(&owner).is_empty(),
            "OTP's two-element heir form sends no ETS-TRANSFER message"
        );
        assert_eq!(
            *reg.get_by_id(id).unwrap().owner.read().unwrap(),
            heir_pid,
            "the table still transfers to the configured heir"
        );
    }

    // -----------------------------------------------------------------------
    // option parsing
    // -----------------------------------------------------------------------

    #[test]
    fn parse_table_options_set_type() {
        let opts_term = list_term(vec![atom("set"), atom("public")]);
        let opts = parse_table_options(&opts_term).unwrap();
        assert_eq!(opts.table_type, TableType::Set);
        assert_eq!(opts.access, AccessMode::Public);
    }

    #[test]
    fn parse_table_options_keypos() {
        let kp = Term::tuple(vec![atom("keypos"), int(2)]);
        let opts_term = list_term(vec![kp]);
        let opts = parse_table_options(&opts_term).unwrap();
        assert_eq!(opts.keypos, 2);
    }

    #[test]
    fn parse_table_options_two_element_heir_has_no_transfer_data() {
        let heir = make_pid(2);
        let opt = tuple(vec![atom("heir"), Term::pid(heir.clone())]);
        let opts = parse_table_options(&list_term(vec![opt])).unwrap();
        assert!(matches!(
            opts.heir,
            HeirConfig::Pid { pid, data: None } if pid == heir
        ));
    }

    #[test]
    fn parse_table_options_unknown_option_is_bad_arg() {
        let opts_term = list_term(vec![atom("unknown_option_xyz")]);
        let result = parse_table_options(&opts_term);
        assert_eq!(result, Err(EtsError::BadArg));
    }

    #[test]
    fn lookup_element_via_registry() {
        let mut reg = new_registry();
        let owner = make_pid(1);
        let id = reg
            .new_table(atom("t"), default_opts(), owner.clone())
            .unwrap();
        let tid = id.to_term();
        reg.insert(&tid, &owner, tuple(vec![int(10), int(20), int(30)]))
            .unwrap();
        let elem = reg.lookup_element(&tid, &owner, int(10), 3).unwrap();
        assert_eq!(elem, int(30));
    }

    // -----------------------------------------------------------------------
    // lookup_element/4 -- default on missing key
    // -----------------------------------------------------------------------

    #[test]
    fn lookup_element_default_returns_default_on_missing_key() {
        // OTP: ets:lookup_element/4 returns Default when Key is absent.
        // Source: erts/emulator/beam/erl_db.c::ets_lookup_element_4 (line 2972).
        let mut reg = new_registry();
        let owner = make_pid(1);
        let id = reg
            .new_table(atom("t"), default_opts(), owner.clone())
            .unwrap();
        let tid = id.to_term();
        let result = reg
            .lookup_element_default(&tid, &owner, int(99), 1, atom("fallback"))
            .unwrap();
        assert_eq!(result, atom("fallback"));
    }

    #[test]
    fn lookup_element_default_returns_element_when_key_found() {
        // OTP: when key exists, lookup_element/4 returns the element like /3.
        let mut reg = new_registry();
        let owner = make_pid(1);
        let id = reg
            .new_table(atom("t"), default_opts(), owner.clone())
            .unwrap();
        let tid = id.to_term();
        reg.insert(&tid, &owner, tuple(vec![int(5), int(42)]))
            .unwrap();
        let result = reg
            .lookup_element_default(&tid, &owner, int(5), 2, atom("fallback"))
            .unwrap();
        assert_eq!(result, int(42));
    }

    #[test]
    fn lookup_element_default_badarg_on_out_of_range_pos() {
        // OTP: ets:lookup_element/4 raises badarg when Pos > tuple_size(Obj).
        // Source: erts/emulator/beam/erl_db.c::ets_lookup_element_4; the
        // out-of-range case still raises badarg (different from missing-key).
        let mut reg = new_registry();
        let owner = make_pid(1);
        let id = reg
            .new_table(atom("t"), default_opts(), owner.clone())
            .unwrap();
        let tid = id.to_term();
        reg.insert(&tid, &owner, tuple(vec![int(5), int(42)]))
            .unwrap();
        let result = reg.lookup_element_default(&tid, &owner, int(5), 99, atom("default"));
        assert_eq!(result, Err(EtsError::ElementNotFound));
    }

    // -----------------------------------------------------------------------
    // update_element/3
    // -----------------------------------------------------------------------

    #[test]
    fn update_element_updates_single_field() {
        // OTP: ets:update_element(T, Key, {Pos, Value}) atomically updates
        // the element at Pos in the stored tuple. Returns true.
        // Source: erts/emulator/beam/erl_db.c::ets_update_element_3 (line 1464).
        let mut reg = new_registry();
        let owner = make_pid(1);
        let id = reg
            .new_table(atom("t"), default_opts(), owner.clone())
            .unwrap();
        let tid = id.to_term();
        reg.insert(&tid, &owner, tuple(vec![int(1), int(10), int(20)]))
            .unwrap();
        // Update position 2 to 99.
        let pv = tuple(vec![int(2), int(99)]);
        let result = reg.update_element(&tid, &owner, int(1), &pv).unwrap();
        assert_eq!(result, atom("true"));
        let updated = reg.lookup(&tid, &owner, int(1)).unwrap();
        let list = term_to_list(&updated).unwrap();
        assert_eq!(list[0], tuple(vec![int(1), int(99), int(20)]));
    }

    #[test]
    fn update_element_list_of_updates_applied_atomically() {
        // OTP: [{Pos,Val}, ...] form applies all updates in one operation.
        // Source: erl_db.c::do_update_element two-pass loop (lines ~1420-1450).
        let mut reg = new_registry();
        let owner = make_pid(1);
        let id = reg
            .new_table(atom("t"), default_opts(), owner.clone())
            .unwrap();
        let tid = id.to_term();
        reg.insert(&tid, &owner, tuple(vec![int(1), int(10), int(20)]))
            .unwrap();
        let pv_list = list_term(vec![
            tuple(vec![int(2), int(77)]),
            tuple(vec![int(3), int(88)]),
        ]);
        let result = reg.update_element(&tid, &owner, int(1), &pv_list).unwrap();
        assert_eq!(result, atom("true"));
        let updated = reg.lookup(&tid, &owner, int(1)).unwrap();
        let list = term_to_list(&updated).unwrap();
        assert_eq!(list[0], tuple(vec![int(1), int(77), int(88)]));
    }

    #[test]
    fn update_element_missing_key_returns_false() {
        // OTP: ets:update_element/3 returns false when key not found.
        // Source: erl_db.c::do_update_element DB_ERROR_BADKEY -> BIF_RET(am_false).
        let mut reg = new_registry();
        let owner = make_pid(1);
        let id = reg
            .new_table(atom("t"), default_opts(), owner.clone())
            .unwrap();
        let tid = id.to_term();
        let pv = tuple(vec![int(2), int(99)]);
        let result = reg.update_element(&tid, &owner, int(999), &pv).unwrap();
        assert_eq!(result, atom("false"));
    }

    #[test]
    fn update_element_keypos_raises_keypos() {
        // OTP: updating the key position is not allowed -> cause `keypos`.
        // Source: erl_db.c::do_update_element "position == keypos" check (line ~1415).
        let mut reg = new_registry();
        let owner = make_pid(1);
        let id = reg
            .new_table(atom("t"), default_opts(), owner.clone())
            .unwrap();
        let tid = id.to_term();
        reg.insert(&tid, &owner, tuple(vec![int(1), int(10)]))
            .unwrap();
        // Attempt to update position 1 (the keypos).
        let pv = tuple(vec![int(1), int(99)]);
        let result = reg.update_element(&tid, &owner, int(1), &pv);
        assert_eq!(result, Err(EtsError::KeyPos));
    }

    #[test]
    fn update_element_bag_table_raises_badarg() {
        // OTP: update_element is not supported for bag/duplicate_bag tables.
        // Source: erl_db.c::do_update_element "!(DB_SET | DB_ORDERED_SET)" check.
        let mut reg = new_registry();
        let owner = make_pid(1);
        let mut opts = default_opts();
        opts.table_type = TableType::Bag;
        let id = reg.new_table(atom("t"), opts, owner.clone()).unwrap();
        let tid = id.to_term();
        let pv = tuple(vec![int(2), int(99)]);
        let result = reg.update_element(&tid, &owner, int(1), &pv);
        assert_eq!(result, Err(EtsError::BadArg));
    }

    #[test]
    fn update_element_default_validation_failure_inserts_nothing() {
        let mut reg = new_registry();
        let owner = make_pid(1);
        let id = reg
            .new_table(atom("t"), default_opts(), owner.clone())
            .unwrap();
        let tid = id.to_term();
        let updates = list_term(vec![
            tuple(vec![int(2), atom("valid")]),
            tuple(vec![int(4), atom("out_of_range")]),
        ]);

        assert_eq!(
            reg.update_element_default(
                &tid,
                &owner,
                atom("k"),
                &updates,
                tuple(vec![atom("k"), int(0), int(0)]),
            ),
            Err(EtsError::BadPosition)
        );
        assert!(
            term_to_list(&reg.tab2list(&tid, &owner).unwrap())
                .unwrap()
                .is_empty()
        );
    }

    // -----------------------------------------------------------------------
    // update_counter/3-4
    // -----------------------------------------------------------------------

    #[test]
    fn update_counter_plain_incr_increments_keypos_plus_one_field() {
        // OTP: ets:update_counter(T, Key, Incr) increments field at keypos+1.
        // Source: erl_db.c::do_update_counter plain integer branch (line ~1526).
        let mut reg = new_registry();
        let owner = make_pid(1);
        let id = reg
            .new_table(atom("t"), default_opts(), owner.clone())
            .unwrap();
        let tid = id.to_term();
        reg.insert(&tid, &owner, tuple(vec![int(1), int(10)]))
            .unwrap();
        let result = reg
            .update_counter(&tid, &owner, int(1), &int(5), None)
            .unwrap();
        assert_eq!(result, int(15));
        // Verify the stored value changed.
        let stored = reg.lookup(&tid, &owner, int(1)).unwrap();
        let list = term_to_list(&stored).unwrap();
        assert_eq!(list[0], tuple(vec![int(1), int(15)]));
    }

    #[test]
    fn update_counter_tuple_op_increments_specified_field() {
        // OTP: ets:update_counter(T, Key, {Pos, Incr}).
        // Source: erl_db.c::do_update_counter tuple-op branch.
        let mut reg = new_registry();
        let owner = make_pid(1);
        let id = reg
            .new_table(atom("t"), default_opts(), owner.clone())
            .unwrap();
        let tid = id.to_term();
        reg.insert(&tid, &owner, tuple(vec![int(1), int(0), int(100)]))
            .unwrap();
        let op = tuple(vec![int(3), int(-10)]);
        let result = reg.update_counter(&tid, &owner, int(1), &op, None).unwrap();
        assert_eq!(result, int(90));
    }

    #[test]
    fn update_counter_warp_op_wraps_when_threshold_exceeded() {
        // OTP: ets:update_counter(T, Key, {Pos, Incr, Threshold, WarpTo}).
        // Source: erl_db.c::do_update_counter threshold/warp logic (line ~1630).
        let mut reg = new_registry();
        let owner = make_pid(1);
        let id = reg
            .new_table(atom("t"), default_opts(), owner.clone())
            .unwrap();
        let tid = id.to_term();
        reg.insert(&tid, &owner, tuple(vec![int(1), int(8)]))
            .unwrap();
        // Increment by 5; if result > 10, wrap to 0.
        let op = tuple(vec![int(2), int(5), int(10), int(0)]);
        let result = reg.update_counter(&tid, &owner, int(1), &op, None).unwrap();
        // 8 + 5 = 13 > 10, so wraps to 0.
        assert_eq!(result, int(0));
    }

    // -----------------------------------------------------------------------
    // update_counter wrap-around differential battery (vs OTP 29.0.5)
    //
    // The threshold/SetValue wrap uses the strict OTP comparison: a positive
    // (or zero) increment wraps only when `result > threshold`; a negative
    // increment wraps only when `result < threshold`. A result that lands
    // EXACTLY on the threshold does NOT wrap. Each expected value below was
    // probed live against the pinned OTP 29.0.5 via `escript`.
    // OTP source: `erl_db.c::do_update_counter` (the
    // `(CMP(incr,0)<0) ? (newcnt<thr) : (newcnt>thr)` warp test, line ~1645).
    // -----------------------------------------------------------------------

    /// Run `ets:update_counter(T, key, Op)` against a freshly-created `set`
    /// table seeded with `seed` (a tuple object), returning the BIF result.
    fn run_update_counter(seed: Term, key: Term, op: Term) -> Result<Term, EtsError> {
        let mut reg = new_registry();
        let owner = make_pid(1);
        let id = reg
            .new_table(atom("t"), default_opts(), owner.clone())
            .unwrap();
        let tid = id.to_term();
        reg.insert(&tid, &owner, seed).unwrap();
        reg.update_counter(&tid, &owner, key, &op, None)
    }

    // Positive increment landing EXACTLY on the threshold must NOT wrap.
    // Live OTP 29.0.5: ets:update_counter(T,k,{2,5,100,0}) with {k,95} -> 100.
    #[test]
    fn update_counter_positive_at_threshold_does_not_wrap() {
        let r = run_update_counter(
            tuple(vec![atom("k"), int(95)]),
            atom("k"),
            tuple(vec![int(2), int(5), int(100), int(0)]),
        )
        .unwrap();
        assert_eq!(r, int(100), "result == threshold must not wrap");
    }

    // Negative increment: wraps only when result < threshold. Live OTP 29.0.5:
    //   {k,5} + {2,-10,0,100} -> 100 (since -5 < 0).
    #[test]
    fn update_counter_negative_below_threshold_wraps() {
        let r = run_update_counter(
            tuple(vec![atom("k"), int(5)]),
            atom("k"),
            tuple(vec![int(2), int(-10), int(0), int(100)]),
        )
        .unwrap();
        assert_eq!(
            r,
            int(100),
            "negative incr below threshold wraps to SetValue"
        );
    }

    // Negative increment landing EXACTLY on the threshold must NOT wrap.
    // Live OTP 29.0.5: {k,5} + {2,-5,0,100} -> 0.
    #[test]
    fn update_counter_negative_at_threshold_does_not_wrap() {
        let r = run_update_counter(
            tuple(vec![atom("k"), int(5)]),
            atom("k"),
            tuple(vec![int(2), int(-5), int(0), int(100)]),
        )
        .unwrap();
        assert_eq!(r, int(0), "negative incr result == threshold must not wrap");
    }

    // A ZERO increment is treated as non-negative: it uses the `result > thr`
    // wrap test, not `result < thr`. Live OTP 29.0.5:
    //   {k,50} + {2,0,40,999} -> 999 (50 > 40, wraps).
    #[test]
    fn update_counter_zero_increment_uses_positive_wrap_direction() {
        let r = run_update_counter(
            tuple(vec![atom("k"), int(50)]),
            atom("k"),
            tuple(vec![int(2), int(0), int(40), int(999)]),
        )
        .unwrap();
        assert_eq!(r, int(999), "zero incr uses the positive (>) wrap test");
    }

    // Multiple ops on the SAME position accumulate sequentially: each op reads
    // the field after the previous op wrote it. Live OTP 29.0.5:
    //   {k,0} + [{2,5},{2,5},{2,5}] -> [5,10,15].
    #[test]
    fn update_counter_multiple_ops_same_position_accumulate() {
        let r = run_update_counter(
            tuple(vec![atom("k"), int(0)]),
            atom("k"),
            list_term(vec![
                tuple(vec![int(2), int(5)]),
                tuple(vec![int(2), int(5)]),
                tuple(vec![int(2), int(5)]),
            ]),
        )
        .unwrap();
        assert_eq!(term_to_list(&r).unwrap(), vec![int(5), int(10), int(15)]);
    }

    // A position out of range raises badarg (cause `position`). Live OTP
    // 29.0.5: ets:update_counter(T,k,{5,1}) with {k,1} -> badarg.
    #[test]
    fn update_counter_position_out_of_range_is_badarg() {
        let r = run_update_counter(
            tuple(vec![atom("k"), int(1)]),
            atom("k"),
            tuple(vec![int(5), int(1)]),
        );
        assert_eq!(r, Err(EtsError::BadPosition));
    }

    // A position equal to the keypos raises badarg (cause `keypos`). Live OTP
    // 29.0.5: ets:update_counter(T,k,{1,1}) with {k,1} -> badarg.
    #[test]
    fn update_counter_position_is_keypos_is_badarg() {
        let r = run_update_counter(
            tuple(vec![atom("k"), int(1)]),
            atom("k"),
            tuple(vec![int(1), int(1)]),
        );
        assert_eq!(r, Err(EtsError::KeyPos));
    }

    // A non-integer counter field raises a plain badarg (no cause). Live OTP
    // 29.0.5: ets:update_counter(T,k,{2,1}) with {k,foo} -> badarg.
    #[test]
    fn update_counter_non_integer_field_is_badarg() {
        let r = run_update_counter(
            tuple(vec![atom("k"), atom("foo")]),
            atom("k"),
            tuple(vec![int(2), int(1)]),
        );
        assert_eq!(r, Err(EtsError::BadArg));
    }

    // update_counter/4 OVERRIDES the default object's key element with the
    // lookup key: a default `{other, 0}` inserted for key `k` becomes `{k, 0}`,
    // then increments. Live OTP 29.0.5:
    //   ets:update_counter(T,k,{2,10},{other,0}) -> 10, table holds {k,10}.
    #[test]
    fn update_counter_default_object_key_is_overridden_by_lookup_key() {
        let mut reg = new_registry();
        let owner = make_pid(1);
        let id = reg
            .new_table(atom("t"), default_opts(), owner.clone())
            .unwrap();
        let tid = id.to_term();
        let default_obj = tuple(vec![atom("other"), int(0)]);
        let r = reg
            .update_counter(
                &tid,
                &owner,
                atom("k"),
                &tuple(vec![int(2), int(10)]),
                Some(default_obj),
            )
            .unwrap();
        assert_eq!(r, int(10));
        // The stored object's key follows the lookup key, not the default's.
        let stored = reg.lookup(&tid, &owner, atom("k")).unwrap();
        assert_eq!(
            term_to_list(&stored).unwrap(),
            vec![tuple(vec![atom("k"), int(10)])]
        );
    }

    #[test]
    fn update_counter_default_validation_failure_inserts_nothing() {
        let mut reg = new_registry();
        let owner = make_pid(1);
        let id = reg
            .new_table(atom("t"), default_opts(), owner.clone())
            .unwrap();
        let tid = id.to_term();
        let ops = list_term(vec![
            tuple(vec![int(2), int(1)]),
            tuple(vec![int(3), int(1)]),
        ]);

        assert_eq!(
            reg.update_counter(
                &tid,
                &owner,
                atom("k"),
                &ops,
                Some(tuple(vec![atom("k"), int(0)])),
            ),
            Err(EtsError::BadPosition)
        );
        assert!(
            term_to_list(&reg.tab2list(&tid, &owner).unwrap())
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn update_counter_list_of_ops_returns_list() {
        // OTP: when a list of ops is supplied, returns a list of new values.
        // Source: erl_db.c::do_update_counter ret_list_prevp branch.
        let mut reg = new_registry();
        let owner = make_pid(1);
        let id = reg
            .new_table(atom("t"), default_opts(), owner.clone())
            .unwrap();
        let tid = id.to_term();
        reg.insert(&tid, &owner, tuple(vec![int(1), int(10), int(20)]))
            .unwrap();
        let ops = list_term(vec![
            tuple(vec![int(2), int(1)]),
            tuple(vec![int(3), int(-5)]),
        ]);
        let result = reg
            .update_counter(&tid, &owner, int(1), &ops, None)
            .unwrap();
        let list = term_to_list(&result).unwrap();
        assert_eq!(list, vec![int(11), int(15)]);
    }

    #[test]
    fn update_counter_missing_key_raises_badkey() {
        // OTP: ets:update_counter/3 raises badarg with cause `badkey` when the
        // key is not found.
        // Source: erl_db.c::do_update_counter `EXI_BAD_KEY` on missing key.
        let mut reg = new_registry();
        let owner = make_pid(1);
        let id = reg
            .new_table(atom("t"), default_opts(), owner.clone())
            .unwrap();
        let tid = id.to_term();
        let result = reg.update_counter(&tid, &owner, int(99), &int(1), None);
        assert_eq!(result, Err(EtsError::BadKey));
    }

    #[test]
    fn update_counter_with_default_inserts_on_missing_key() {
        // OTP: ets:update_counter/4 inserts default if key absent, then increments.
        // Source: ets_update_counter_4 (line 1715).
        let mut reg = new_registry();
        let owner = make_pid(1);
        let id = reg
            .new_table(atom("t"), default_opts(), owner.clone())
            .unwrap();
        let tid = id.to_term();
        let default_obj = tuple(vec![int(42), int(0)]);
        let result = reg
            .update_counter(&tid, &owner, int(42), &int(3), Some(default_obj))
            .unwrap();
        assert_eq!(result, int(3));
    }

    // -----------------------------------------------------------------------
    // foldl / foldr
    // -----------------------------------------------------------------------

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    struct SumProcess {
        /// The calls received: (fun_term, [obj, acc]).
        calls: Vec<(Term, Vec<Term>)>,
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    impl SumProcess {
        fn new() -> Self {
            Self { calls: Vec::new() }
        }
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    impl dreamvm_bif_traits::BifProcess for SumProcess {
        type Ctx<'a> = ();
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        fn set_exception(&mut self, _exc: dreamvm_error::Exception) {}
        fn charge_reductions(&mut self, _cost: u32) {}
        fn apply_fun(
            &mut self,
            fun_term: &Term,
            args: &[Term],
            _ctx: Option<&mut ()>,
        ) -> Result<Term, dreamvm_error::Exception> {
            self.calls.push((fun_term.clone(), args.to_vec()));
            // Accumulator is args[1]; object is args[0].  Sum integers.
            let val = match args[0].view() {
                ReprView::Tuple(elems) => match &elems.get(1) {
                    Some(t) => match t.view() {
                        ReprView::Int(n) => n,
                        _ => 0,
                    },
                    None => 0,
                },
                _ => 0,
            };
            let acc = match args[1].view() {
                ReprView::Int(n) => n,
                _ => 0,
            };
            Ok(Term::int(acc + val))
        }
    }

    #[test]
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn foldl_sums_all_values() {
        // OTP: ets:foldl(Fun, Acc0, Tab) folds left over table objects.
        // Source: lib/stdlib/src/ets.erl::foldl/3 (line 2487).
        let mut reg = new_registry();
        let owner = make_pid(1);
        let id = reg
            .new_table(atom("t"), default_opts(), owner.clone())
            .unwrap();
        let tid = id.to_term();
        reg.insert(&tid, &owner, tuple(vec![int(1), int(10)]))
            .unwrap();
        reg.insert(&tid, &owner, tuple(vec![int(2), int(20)]))
            .unwrap();
        reg.insert(&tid, &owner, tuple(vec![int(3), int(30)]))
            .unwrap();
        let mut proc = SumProcess::new();
        let fun_term = atom("fake_fun"); // value is irrelevant; SumProcess ignores it
        let bif_return = reg
            .foldl(&mut proc, None, &tid, &owner, &fun_term, int(0))
            .unwrap();
        // Sum of values: 10 + 20 + 30 = 60.
        // Stub process uses synchronous apply_fun path: returns NativeOutcome::Return.
        let result = match bif_return {
            NativeOutcome::Return(t) => t,
            other => panic!("expected NativeOutcome::Return, got {:?}", other),
        };
        assert_eq!(result, int(60));
        // Three calls made.
        assert_eq!(proc.calls.len(), 3);
    }

    #[test]
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn foldl_threads_real_ctx_to_fold_fun() {
        // A.2 regression: the ETS HO fold path must thread the *real* process
        // context into apply_fun, not None. Before F.3/A.2 the interp dispatch
        // arm could only pass None (borrow conflict), so a fold fun could not
        // reach spawn/send/self/other-ETS. Here the process's Ctx is a counter
        // standing in for "the fund touched the process context"; the fold fun
        // bumps it once per object, proving the context arrived live.
        struct CtxAwareProcess;
        struct Recorder {
            touches: u32,
        }
        impl dreamvm_bif_traits::BifProcess for CtxAwareProcess {
            type Ctx<'a> = Recorder;
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            fn set_exception(&mut self, _exc: dreamvm_error::Exception) {}
            fn charge_reductions(&mut self, _cost: u32) {}
            fn apply_fun(
                &mut self,
                _fun_term: &Term,
                args: &[Term],
                ctx: Option<&mut Recorder>,
            ) -> Result<Term, dreamvm_error::Exception> {
                // The fund "reaches a process BIF" by touching the ctx.
                let rec = ctx.expect("fold fun must receive the real ctx, not None");
                rec.touches += 1;
                Ok(args[1].clone()) // pass acc through
            }
        }

        let mut reg = new_registry();
        let owner = make_pid(1);
        let id = reg
            .new_table(atom("t"), default_opts(), owner.clone())
            .unwrap();
        let tid = id.to_term();
        reg.insert(&tid, &owner, tuple(vec![int(1), int(10)]))
            .unwrap();
        reg.insert(&tid, &owner, tuple(vec![int(2), int(20)]))
            .unwrap();
        let mut proc = CtxAwareProcess;
        let mut recorder = Recorder { touches: 0 };
        let _ = reg
            .foldl(
                &mut proc,
                Some(&mut recorder),
                &tid,
                &owner,
                &atom("f"),
                atom("seed"),
            )
            .unwrap();
        assert_eq!(
            recorder.touches, 2,
            "fold fun must reach the threaded ctx once per object"
        );
    }

    #[test]
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn foldl_empty_table_returns_initial_acc() {
        // OTP: ets:foldl on an empty table returns Acc0.
        let mut reg = new_registry();
        let owner = make_pid(1);
        let id = reg
            .new_table(atom("t"), default_opts(), owner.clone())
            .unwrap();
        let tid = id.to_term();
        let mut proc = SumProcess::new();
        let bif_return = reg
            .foldl(&mut proc, None, &tid, &owner, &atom("f"), int(42))
            .unwrap();
        let result = match bif_return {
            NativeOutcome::Return(t) => t,
            other => panic!("expected NativeOutcome::Return, got {:?}", other),
        };
        assert_eq!(result, int(42));
        assert!(proc.calls.is_empty());
    }

    #[test]
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn foldr_sums_all_values() {
        // OTP: ets:foldr(Fun, Acc0, Tab) folds right over table objects.
        // Source: lib/stdlib/src/ets.erl::foldr/3 (line 2529).
        // For a sum the order does not affect the result; we verify the call
        // count and final accumulator.
        let mut reg = new_registry();
        let owner = make_pid(1);
        let mut opts = default_opts();
        opts.table_type = TableType::OrderedSet;
        let id = reg.new_table(atom("t"), opts, owner.clone()).unwrap();
        let tid = id.to_term();
        reg.insert(&tid, &owner, tuple(vec![int(1), int(5)]))
            .unwrap();
        reg.insert(&tid, &owner, tuple(vec![int(2), int(15)]))
            .unwrap();
        let mut proc = SumProcess::new();
        let bif_return = reg
            .foldr(&mut proc, None, &tid, &owner, &atom("f"), int(0))
            .unwrap();
        let result = match bif_return {
            NativeOutcome::Return(t) => t,
            other => panic!("expected NativeOutcome::Return, got {:?}", other),
        };
        assert_eq!(result, int(20));
        assert_eq!(proc.calls.len(), 2);
    }

    #[test]
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn foldr_ordered_set_visits_in_reverse_key_order() {
        // For ordered_set, foldr visits keys in descending order.
        // We verify this by tracking which key (element 1) each call sees.
        struct TrackingProcess {
            visited_keys: Vec<i64>,
        }
        impl dreamvm_bif_traits::BifProcess for TrackingProcess {
            type Ctx<'a> = ();
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            fn set_exception(&mut self, _exc: dreamvm_error::Exception) {}
            fn charge_reductions(&mut self, _cost: u32) {}
            fn apply_fun(
                &mut self,
                _fun_term: &Term,
                args: &[Term],
                _ctx: Option<&mut ()>,
            ) -> Result<Term, dreamvm_error::Exception> {
                if let ReprView::Tuple(elems) = args[0].view()
                    && let ReprView::Int(k) = elems[0].view()
                {
                    self.visited_keys.push(k);
                }
                Ok(args[1].clone()) // pass acc through
            }
        }

        let mut reg = new_registry();
        let owner = make_pid(1);
        let mut opts = default_opts();
        opts.table_type = TableType::OrderedSet;
        let id = reg.new_table(atom("t"), opts, owner.clone()).unwrap();
        let tid = id.to_term();
        for k in [3i64, 1, 2] {
            reg.insert(&tid, &owner, tuple(vec![int(k), int(k * 10)]))
                .unwrap();
        }
        let mut proc = TrackingProcess {
            visited_keys: Vec::new(),
        };
        reg.foldr(&mut proc, None, &tid, &owner, &atom("f"), atom("nil"))
            .unwrap();
        // Ordered_set foldr must visit in descending key order.
        assert_eq!(proc.visited_keys, vec![3, 2, 1]);
    }

    // -----------------------------------------------------------------------
    // +e ETS table-limit enforcement (#res-2)
    // -----------------------------------------------------------------------

    /// `new_table` returns `Err(EtsError::SystemLimit)` once the limit is hit.
    ///
    /// OTP source: `erl_db.c::ets_new_2` raises `EXC_SYSTEM_LIMIT` when
    /// `erts_no_of_ets_tables >= db_max_tabs`.
    #[test]
    fn new_table_enforces_max_tables_limit() {
        let mut reg = new_registry();
        // Use a deliberately tiny internal cap to exercise the boundary;
        // public `+e` configuration follows OTP's 8,192 minimum.
        reg.max_tables = 2;
        let owner = make_pid(1);

        // Two tables -- at the limit: both should succeed.
        reg.new_table(atom("t1"), default_opts(), owner.clone())
            .expect("table 1 ok");
        reg.new_table(atom("t2"), default_opts(), owner.clone())
            .expect("table 2 ok");

        // One over the limit must fail with SystemLimit.
        let err = reg
            .new_table(atom("t3"), default_opts(), owner)
            .expect_err("must fail at limit");
        assert_eq!(err, EtsError::SystemLimit);
    }

    /// Creating one table below the limit (limit=1, create 1) must succeed.
    #[test]
    fn new_table_just_below_limit_succeeds() {
        let mut reg = new_registry();
        reg.max_tables = 3;
        let owner = make_pid(1);

        for i in 0..3u32 {
            let name = format!("t{i}");
            reg.new_table(atom(&name), default_opts(), owner.clone())
                .unwrap_or_else(|e| panic!("table {i} should succeed, got {e:?}"));
        }
        // The 4th must fail.
        let err = reg
            .new_table(atom("t_over"), default_opts(), owner)
            .expect_err("must fail beyond limit");
        assert_eq!(err, EtsError::SystemLimit);
    }

    /// `SystemLimit` maps to `error:system_limit` (not `error:badarg`).
    #[test]
    fn system_limit_error_maps_to_system_limit_exception() {
        use dreamvm_error::Class;
        let exc = EtsError::SystemLimit.into_exception();
        // Must be an `error`-class exception.
        assert!(
            matches!(exc.class, Class::Error),
            "system_limit must be an error-class exception"
        );
        // Reason must be the atom `system_limit`.
        use dreamvm_term::ReprView;
        if let ReprView::Atom(idx) = exc.value.view() {
            assert_eq!(idx.atom().as_str(), "system_limit");
        } else {
            panic!("system_limit exception reason must be an atom");
        }
    }

    /// `set_max_tables` / `max_tables` follow OTP's 8,192 minimum.
    #[test]
    fn max_tables_default_and_setter() {
        let mut reg = new_registry();
        assert_eq!(
            reg.max_tables(),
            EtsRegistry::DEFAULT_MAX_TABLES,
            "default must match pinned OTP"
        );
        reg.set_max_tables(2);
        assert_eq!(reg.max_tables(), EtsRegistry::DEFAULT_MAX_TABLES);
        reg.set_max_tables(9999);
        assert_eq!(reg.max_tables(), 9999);
    }

    // -----------------------------------------------------------------------
    // ep-1: read_concurrency / write_concurrency flags stored and read back
    // -----------------------------------------------------------------------

    /// `{read_concurrency, true}` is stored and reflected by `ets:info/2`.
    ///
    /// OTP: `ets:info(T, read_concurrency)` returns `true` when the table
    /// was created with `{read_concurrency, true}`.
    /// OTP source: `erl_db.c::ets_info_2` case for `am_read_concurrency`.
    #[test]
    fn read_concurrency_flag_stored_and_read_back() {
        let mut reg = new_registry();
        let owner = make_pid(1);
        let opts_term = list_term(vec![
            atom("set"),
            tuple(vec![atom("read_concurrency"), atom("true")]),
        ]);
        let opts = parse_table_options(&opts_term).unwrap();
        assert!(opts.read_concurrency, "flag must be set");
        let id = reg.new_table(atom("rc_tab"), opts, owner.clone()).unwrap();
        let tid = id.to_term();
        let info_val = reg.info_item(&tid, &owner, "read_concurrency").unwrap();
        assert!(
            matches!(info_val.view(), ReprView::Atom(a) if a.atom().as_str() == "true"),
            "ets:info(T, read_concurrency) must return true, got {info_val:?}"
        );
    }

    /// `{write_concurrency, true}` is stored and reflected by `ets:info/2`.
    #[test]
    fn write_concurrency_flag_stored_and_read_back() {
        let mut reg = new_registry();
        let owner = make_pid(1);
        let opts_term = list_term(vec![
            atom("set"),
            tuple(vec![atom("write_concurrency"), atom("true")]),
        ]);
        let opts = parse_table_options(&opts_term).unwrap();
        assert_eq!(
            opts.write_concurrency,
            WriteConcurrency::On,
            "flag must be set"
        );
        let id = reg.new_table(atom("wc_tab"), opts, owner.clone()).unwrap();
        let tid = id.to_term();
        let info_val = reg.info_item(&tid, &owner, "write_concurrency").unwrap();
        assert!(
            matches!(info_val.view(), ReprView::Atom(a) if a.atom().as_str() == "true"),
            "ets:info(T, write_concurrency) must return true, got {info_val:?}"
        );
    }

    /// A fresh (never-fixed) table reports `false` for `fixed`,
    /// `safe_fixed`, and `safe_fixed_monotonic_time` -- not `undefined`.
    ///
    /// DREAM's snapshot-based traversal is fixation-free, but logical fixation
    /// is still observable after `safe_fixtable/2`. A table that has never been
    /// fixed therefore reports OTP's unfixed value for all three items.
    ///
    /// OTP source: `erl_db.c::ets_info_2` cases for `am_fixed`,
    /// `am_safe_fixed`, and `am_safe_fixed_monotonic_time` (each returns
    /// `am_false` when the table is not fixated).
    #[test]
    fn fresh_table_reports_false_for_fixed_items() {
        let mut reg = new_registry();
        let owner = make_pid(1);
        let opts = parse_table_options(&list_term(vec![atom("set")])).unwrap();
        let id = reg.new_table(atom("fix_tab"), opts, owner.clone()).unwrap();
        let tid = id.to_term();
        for item in ["fixed", "safe_fixed", "safe_fixed_monotonic_time"] {
            let val = reg.info_item(&tid, &owner, item).unwrap();
            assert!(
                matches!(val.view(), ReprView::Atom(a) if a.atom().as_str() == "false"),
                "ets:info(T, {item}) must return false (not undefined), got {val:?}"
            );
        }
    }

    /// `{write_concurrency, auto}` is accepted and retained as `auto`.
    ///
    /// OTP: `write_concurrency` accepts `boolean() | auto |
    /// {debug_hash_fixed_number_of_locks, N}`; `auto` enables adaptive
    /// write-concurrency and is reported back distinctly by `ets:info/2` (not
    /// collapsed to `true`). Verified live on OTP 29.0.5:
    /// `ets:info(ets:new(t,[{write_concurrency,auto}]), write_concurrency)`
    /// returns `auto`.
    /// OTP source: `erl_db.c::ets_new_2` option parser; `db_table_info`
    /// lines 5483-5496.
    #[test]
    fn write_concurrency_auto_is_accepted() {
        let opts_term = list_term(vec![
            atom("set"),
            tuple(vec![atom("write_concurrency"), atom("auto")]),
        ]);
        let opts = parse_table_options(&opts_term).unwrap();
        assert_eq!(
            opts.write_concurrency,
            WriteConcurrency::Auto,
            "`auto` must be retained distinctly for read-back"
        );
    }

    /// Non-boolean concurrency option values raise badarg, matching OTP.
    ///
    /// OTP's `ets:new/2` option loop accepts only `true`/`false` for
    /// `read_concurrency` and `decentralized_counters`, and
    /// `true`/`false`/`auto`/`{debug_hash_fixed_number_of_locks, N}` for
    /// `write_concurrency`; any other value breaks the loop and raises badarg
    /// (`erl_db.c::ets_new_2`, lines 2619-2680). Verified live on OTP 29.0.5:
    /// `ets:new(t, [{read_concurrency, 1}])` and
    /// `ets:new(t, [{write_concurrency, foo}])` both raise badarg.
    #[test]
    fn new_rejects_non_bool_concurrency_options() {
        let bad_read = list_term(vec![
            atom("set"),
            tuple(vec![atom("read_concurrency"), Term::int(1)]),
        ]);
        assert_eq!(parse_table_options(&bad_read), Err(EtsError::BadArg));

        let bad_write = list_term(vec![
            atom("set"),
            tuple(vec![atom("write_concurrency"), atom("foo")]),
        ]);
        assert_eq!(parse_table_options(&bad_write), Err(EtsError::BadArg));

        let bad_dec = list_term(vec![
            atom("set"),
            tuple(vec![atom("decentralized_counters"), Term::int(0)]),
        ]);
        assert_eq!(parse_table_options(&bad_dec), Err(EtsError::BadArg));
    }

    /// `{read_concurrency, false}` stores false (default already, but explicit).
    #[test]
    fn read_concurrency_false_is_stored() {
        let opts_term = list_term(vec![tuple(vec![atom("read_concurrency"), atom("false")])]);
        let opts = parse_table_options(&opts_term).unwrap();
        assert!(!opts.read_concurrency);
    }

    /// `setopts/2` rejects `read_concurrency`: it is a creation-only option.
    ///
    /// OTP's `ets:setopts/2` switch (`erl_db.c::ets_setopts_2`) has only
    /// `am_heir` and `am_protection` arms; every other key (including
    /// `read_concurrency`) hits `default: goto badarg`. Verified live on
    /// OTP 29.0.5: `ets:setopts(T, {read_concurrency, true})` raises badarg.
    #[test]
    fn setopts_read_concurrency_is_rejected() {
        let mut reg = new_registry();
        let owner = make_pid(1);
        let id = reg
            .new_table(atom("rc2"), default_opts(), owner.clone())
            .unwrap();
        let tid = id.to_term();
        let opt = tuple(vec![atom("read_concurrency"), atom("true")]);
        assert_eq!(reg.setopts(&tid, &owner, &opt), Err(EtsError::BadArg));
        let opt_false = tuple(vec![atom("read_concurrency"), atom("false")]);
        assert_eq!(reg.setopts(&tid, &owner, &opt_false), Err(EtsError::BadArg));
    }

    /// `setopts/2` rejects `write_concurrency`: creation-only, like
    /// `read_concurrency`. Verified live on OTP 29.0.5.
    #[test]
    fn setopts_write_concurrency_is_rejected() {
        let mut reg = new_registry();
        let owner = make_pid(1);
        let id = reg
            .new_table(atom("wc2"), default_opts(), owner.clone())
            .unwrap();
        let tid = id.to_term();
        let opt = tuple(vec![atom("write_concurrency"), atom("true")]);
        assert_eq!(reg.setopts(&tid, &owner, &opt), Err(EtsError::BadArg));
    }

    // -----------------------------------------------------------------------
    // ep-2: decentralized_counters flag stored and read back
    // -----------------------------------------------------------------------

    /// `{decentralized_counters, true}` is stored and reflected by `ets:info/2`.
    ///
    /// OTP: `ets:info(T, decentralized_counters)` returns the flag value.
    /// OTP source: `erl_db.c::ets_info_2` case for `am_decentralized_counters`.
    #[test]
    fn decentralized_counters_stored_and_read_back() {
        let mut reg = new_registry();
        let owner = make_pid(1);
        let opts_term = list_term(vec![
            atom("set"),
            tuple(vec![atom("decentralized_counters"), atom("true")]),
        ]);
        let opts = parse_table_options(&opts_term).unwrap();
        assert!(opts.decentralized_counters, "flag must be set");
        let id = reg.new_table(atom("dc_tab"), opts, owner.clone()).unwrap();
        let tid = id.to_term();
        let info_val = reg
            .info_item(&tid, &owner, "decentralized_counters")
            .unwrap();
        assert!(
            matches!(info_val.view(), ReprView::Atom(a) if a.atom().as_str() == "true"),
            "ets:info(T, decentralized_counters) must return true, got {info_val:?}"
        );
    }

    /// `{decentralized_counters, false}` is the default; `ets:info` returns false.
    #[test]
    fn decentralized_counters_default_is_false() {
        let mut reg = new_registry();
        let owner = make_pid(1);
        let id = reg
            .new_table(atom("dc_def"), default_opts(), owner.clone())
            .unwrap();
        let tid = id.to_term();
        let info_val = reg
            .info_item(&tid, &owner, "decentralized_counters")
            .unwrap();
        assert!(
            matches!(info_val.view(), ReprView::Atom(a) if a.atom().as_str() == "false"),
            "default decentralized_counters must be false"
        );
    }

    /// `setopts/2` rejects `decentralized_counters`: creation-only option.
    /// Verified live on OTP 29.0.5:
    /// `ets:setopts(T, {decentralized_counters, true})` raises badarg.
    #[test]
    fn setopts_decentralized_counters_is_rejected() {
        let mut reg = new_registry();
        let owner = make_pid(1);
        let id = reg
            .new_table(atom("dc_so"), default_opts(), owner.clone())
            .unwrap();
        let tid = id.to_term();
        let opt = tuple(vec![atom("decentralized_counters"), atom("true")]);
        assert_eq!(reg.setopts(&tid, &owner, &opt), Err(EtsError::BadArg));
    }

    // -----------------------------------------------------------------------
    // ets:select_count/2
    //
    // OTP source: erts/emulator/beam/erl_db.c::ets_select_count_2 (line 4096).
    // Body-must-be-`true` rule: erl_db_hash.c::select_count_on_match_res
    // (line 2700) -- objects whose body evaluates to anything other than `true`
    // are not counted.
    // -----------------------------------------------------------------------

    /// `select_count/2` returns 0 for an empty table.
    #[test]
    fn select_count_empty_table_returns_zero() {
        let mut reg = new_registry();
        let owner = make_pid(1);
        let id = reg
            .new_table(atom("sc_empty"), default_opts(), owner.clone())
            .unwrap();
        let tid = id.to_term();
        // Match-all spec with body `true`.
        let head = tuple(vec![atom("_"), atom("_")]);
        let spec = list_term(vec![tuple(vec![
            head,
            Term::nil(),
            list_term(vec![atom("true")]),
        ])]);
        let result = reg.select_count(&tid, &owner, &spec).unwrap();
        assert!(
            matches!(result.view(), ReprView::Int(0)),
            "empty table must return 0, got {result:?}"
        );
    }

    /// `select_count/2` counts all objects when the spec matches everything.
    #[test]
    fn select_count_all_objects() {
        let mut reg = new_registry();
        let owner = make_pid(1);
        let id = reg
            .new_table(atom("sc_all"), default_opts(), owner.clone())
            .unwrap();
        let tid = id.to_term();
        for i in 1i64..=4 {
            reg.insert(&tid, &owner, tuple(vec![int(i), int(i * 10)]))
                .unwrap();
        }
        let head = tuple(vec![atom("_"), atom("_")]);
        let spec = list_term(vec![tuple(vec![
            head,
            Term::nil(),
            list_term(vec![atom("true")]),
        ])]);
        let result = reg.select_count(&tid, &owner, &spec).unwrap();
        assert!(
            matches!(result.view(), ReprView::Int(4)),
            "must count all 4 objects, got {result:?}"
        );
    }

    /// `select_count/2` only counts objects whose guard passes.
    #[test]
    fn select_count_with_guard_filters() {
        let mut reg = new_registry();
        let owner = make_pid(1);
        let id = reg
            .new_table(atom("sc_guard"), default_opts(), owner.clone())
            .unwrap();
        let tid = id.to_term();
        for i in 1i64..=6 {
            reg.insert(&tid, &owner, tuple(vec![int(i), int(0)]))
                .unwrap();
        }
        // Spec: [{{'$1', '_'}, [{'>', '$1', 3}], [true]}] -- count keys > 3.
        let head = tuple(vec![atom("$1"), atom("_")]);
        let guard = tuple(vec![atom(">"), atom("$1"), int(3)]);
        let body = list_term(vec![atom("true")]);
        let spec = list_term(vec![tuple(vec![head, list_term(vec![guard]), body])]);
        let result = reg.select_count(&tid, &owner, &spec).unwrap();
        assert!(
            matches!(result.view(), ReprView::Int(3)),
            "keys 4,5,6 must be counted (3 total), got {result:?}"
        );
    }

    // -----------------------------------------------------------------------
    // ets:rename/2
    //
    // OTP source: erts/emulator/beam/erl_db.c::ets_rename_2 (line 2444).
    // Named table: removes old name from meta_name_tab, inserts new one;
    // returns NewName.  Non-named: updates internal name field; returns tid.
    // -----------------------------------------------------------------------

    /// `rename/2` on a named table returns the new name and updates the index.
    #[test]
    fn rename_named_table_returns_new_name_and_updates_index() {
        let mut reg = new_registry();
        let owner = make_pid(1);
        let mut opts = default_opts();
        opts.named_table = true;
        let id = reg
            .new_table(atom("old_name"), opts, owner.clone())
            .unwrap();
        let tid = id.to_term();
        let result = reg.rename(&tid, &owner, atom("new_name")).unwrap();
        // Return value must be the new name atom.
        assert!(
            matches!(result.view(), ReprView::Atom(a) if a.atom().as_str() == "new_name"),
            "rename must return new name atom, got {result:?}"
        );
        // Old name must no longer resolve.
        assert!(
            reg.get_by_name("old_name").is_none(),
            "old name must be removed from index"
        );
        // New name must resolve to the same table.
        let arc = reg
            .get_by_name("new_name")
            .expect("new name must be indexed");
        assert_eq!(arc.id, id.0);
    }

    /// `rename/2` on an UNNAMED table updates the metadata name but must not
    /// register it as a named table: the return value is the tid, `ets:all/0`
    /// still lists the tid (never the synthetic atom), and `ets:info(T, name)`
    /// reflects the new name.
    ///
    /// Live OTP 29.0.5: `ets:rename(Tid, newname)` returns the original tid;
    /// `lists:member(newname, ets:all())` is `false`; `ets:info(T, name)`
    /// returns `newname`.
    #[test]
    fn rename_unnamed_table_does_not_leak_into_all() {
        let mut reg = new_registry();
        let owner = make_pid(1);
        // Unnamed table (default_opts has named_table = false).
        let id = reg
            .new_table(atom("orig"), default_opts(), owner.clone())
            .unwrap();
        // N5: the tid is the minted reference, not an integer.
        let tid = reg.tid_term_for(id).unwrap();
        assert!(
            matches!(tid.view(), ReprView::Ref(_)),
            "anonymous tid must be a reference (N5)"
        );
        let result = reg.rename(&tid, &owner, atom("newname")).unwrap();
        // Return value is the tid, not the new atom.
        assert_eq!(result, tid, "rename of unnamed table must return the tid");
        // ets:all/0 must list the tid (a reference), never the synthetic atom.
        let all = reg.all_table_terms();
        assert!(
            all.contains(&tid),
            "ets:all/0 must list the unnamed table's reference tid"
        );
        assert!(
            !all.iter()
                .any(|t| matches!(t.view(), ReprView::Atom(a) if a.atom().as_str() == "newname")),
            "ets:all/0 must NOT surface the renamed atom for an unnamed table"
        );
        // The new name must not be resolvable by name (not registered).
        assert!(
            reg.get_by_name("newname").is_none(),
            "renamed unnamed table must not be registered in the named index"
        );
        // ets:info(T, name) reflects the new name metadata.
        let name_info = reg.info_item(&tid, &owner, "name").unwrap();
        assert!(
            matches!(name_info.view(), ReprView::Atom(a) if a.atom().as_str() == "newname"),
            "ets:info(T, name) must reflect the renamed metadata, got {name_info:?}"
        );
    }

    /// Renaming an unnamed table twice must keep it unnamed: after the first
    /// rename the table carries a `name` term, but it must not become a named
    /// table, so the second rename still returns the tid and does not register
    /// the name in the index.
    #[test]
    fn rename_unnamed_table_twice_stays_unnamed() {
        let mut reg = new_registry();
        let owner = make_pid(1);
        let id = reg
            .new_table(atom("orig"), default_opts(), owner.clone())
            .unwrap();
        let tid = id.to_term();
        reg.rename(&tid, &owner, atom("first")).unwrap();
        let second = reg.rename(&tid, &owner, atom("second")).unwrap();
        assert_eq!(second, tid, "second rename must still return the tid");
        assert!(
            reg.get_by_name("first").is_none() && reg.get_by_name("second").is_none(),
            "neither rename target may enter the named index"
        );
    }

    /// `rename/2` rejects a non-atom new name with badarg.
    #[test]
    fn rename_non_atom_new_name_raises_badarg() {
        let mut reg = new_registry();
        let owner = make_pid(1);
        let id = reg
            .new_table(atom("r_tab"), default_opts(), owner.clone())
            .unwrap();
        let tid = id.to_term();
        let result = reg.rename(&tid, &owner, int(42));
        assert_eq!(result, Err(EtsError::BadArg));
    }

    /// `rename/2` rejects a non-owner caller with access denied.
    #[test]
    fn rename_by_non_owner_returns_access_denied() {
        let mut reg = new_registry();
        let owner = make_pid(1);
        let other = make_pid(2);
        let id = reg
            .new_table(atom("r_own"), default_opts(), owner.clone())
            .unwrap();
        let tid = id.to_term();
        let result = reg.rename(&tid, &other, atom("new_name"));
        assert_eq!(result, Err(EtsError::AccessDenied));
    }

    // -----------------------------------------------------------------------
    // ets:take/2
    //
    // OTP source: erts/emulator/beam/erl_db.c::ets_take_2 (line 1355).
    // Atomically removes and returns all objects matching the key.
    // -----------------------------------------------------------------------

    /// `take/2` removes and returns the object; subsequent lookup is empty.
    #[test]
    fn take_removes_and_returns_object() {
        let mut reg = new_registry();
        let owner = make_pid(1);
        let id = reg
            .new_table(atom("take_tab"), default_opts(), owner.clone())
            .unwrap();
        let tid = id.to_term();
        reg.insert(&tid, &owner, tuple(vec![int(1), atom("val")]))
            .unwrap();
        let result = reg.take(&tid, &owner, int(1)).unwrap();
        let list = term_to_list(&result).unwrap();
        assert_eq!(list.len(), 1, "take must return the single object");
        // Subsequent lookup must be empty.
        let after = reg.lookup(&tid, &owner, int(1)).unwrap();
        assert!(
            matches!(after.view(), ReprView::Nil),
            "key must be gone after take, got {after:?}"
        );
    }

    /// `take/2` on a missing key returns an empty list (not an error).
    #[test]
    fn take_missing_key_returns_empty_list() {
        let mut reg = new_registry();
        let owner = make_pid(1);
        let id = reg
            .new_table(atom("take_empty"), default_opts(), owner.clone())
            .unwrap();
        let tid = id.to_term();
        let result = reg.take(&tid, &owner, int(99)).unwrap();
        assert!(
            matches!(result.view(), ReprView::Nil),
            "take on missing key must return [], got {result:?}"
        );
    }

    /// Every storage backend removes the row under one write transaction:
    /// when two writers race, exactly one receives the removed objects.
    #[test]
    fn concurrent_take_has_exactly_one_winner_across_backends() {
        use std::sync::Barrier;

        for table_type in [
            TableType::Set,
            TableType::Bag,
            TableType::DuplicateBag,
            TableType::OrderedSet,
        ] {
            for read_concurrency in [false, true] {
                let mut reg = new_registry();
                let owner = make_pid(1);
                let mut opts = default_opts();
                opts.table_type = table_type;
                opts.access = AccessMode::Public;
                opts.read_concurrency = read_concurrency;
                let id = reg
                    .new_table(
                        atom(&format!("take_{table_type:?}_{read_concurrency}")),
                        opts,
                        owner.clone(),
                    )
                    .unwrap();
                let tid = id.to_term();

                assert!(
                    matches!(
                        reg.take(&tid, &owner, int(99)).unwrap().view(),
                        ReprView::Nil
                    ),
                    "missing take must return [] for {table_type:?}, \
                     read_concurrency={read_concurrency}"
                );

                let mut expected = vec![tuple(vec![int(1), atom("first")])];
                if table_type.is_bag() {
                    expected.push(tuple(vec![int(1), atom("second")]));
                }
                if table_type == TableType::DuplicateBag {
                    expected.push(tuple(vec![int(1), atom("first")]));
                }
                for object in &expected {
                    reg.insert(&tid, &owner, object.clone()).unwrap();
                }

                let reg = Arc::new(reg);
                let barrier = Arc::new(Barrier::new(3));
                let spawn_taker = |caller: DreamPid| {
                    let reg = Arc::clone(&reg);
                    let barrier = Arc::clone(&barrier);
                    std::thread::spawn(move || {
                        barrier.wait();
                        let result = reg.take(&id.to_term(), &caller, int(1)).unwrap();
                        if matches!(result.view(), ReprView::Nil) {
                            return (true, 0, 0, 0);
                        }
                        let actual = term_to_list(&result).unwrap();
                        let first = tuple(vec![int(1), atom("first")]);
                        let second = tuple(vec![int(1), atom("second")]);
                        let first_count = actual
                            .iter()
                            .filter(|candidate| *candidate == &first)
                            .count();
                        let second_count = actual
                            .iter()
                            .filter(|candidate| *candidate == &second)
                            .count();
                        (false, actual.len(), first_count, second_count)
                    })
                };
                let first = spawn_taker(make_pid(2));
                let second = spawn_taker(make_pid(3));
                barrier.wait();
                let first = first.join().unwrap();
                let second = second.join().unwrap();
                assert_ne!(
                    first.0, second.0,
                    "exactly one concurrent take must win for {table_type:?}, \
                     read_concurrency={read_concurrency}"
                );

                let winner = if first.0 { second } else { first };
                assert_eq!(
                    winner.1,
                    expected.len(),
                    "winner must receive every row for {table_type:?}, \
                     read_concurrency={read_concurrency}"
                );
                let expected_first_count = if table_type == TableType::DuplicateBag {
                    2
                } else {
                    1
                };
                let expected_second_count = usize::from(table_type.is_bag());
                assert_eq!(
                    (winner.2, winner.3),
                    (expected_first_count, expected_second_count),
                    "winner returned the wrong object multiset for {table_type:?}, \
                     read_concurrency={read_concurrency}"
                );
                assert_eq!(
                    reg.get_by_id(id).unwrap().item_count(),
                    0,
                    "take must update the live object count"
                );
                assert!(
                    matches!(
                        reg.lookup(&tid, &owner, int(1)).unwrap().view(),
                        ReprView::Nil
                    ),
                    "the removed key must remain absent"
                );
            }
        }
    }

    /// Ordered tables route integer/float aliases to the same stored key,
    /// including when the backend is sharded.
    #[test]
    fn take_ordered_set_accepts_numeric_key_aliases() {
        for read_concurrency in [false, true] {
            let mut reg = new_registry();
            let owner = make_pid(1);
            let mut opts = default_opts();
            opts.table_type = TableType::OrderedSet;
            opts.read_concurrency = read_concurrency;
            let id = reg
                .new_table(
                    atom(&format!("take_numeric_alias_{read_concurrency}")),
                    opts,
                    owner.clone(),
                )
                .unwrap();
            let tid = id.to_term();
            let object = tuple(vec![int(1), atom("value")]);
            reg.insert(&tid, &owner, object.clone()).unwrap();

            let result = term_to_list(&reg.take(&tid, &owner, Term::float(1.0)).unwrap()).unwrap();
            assert_eq!(result, vec![object]);
            assert_eq!(reg.get_by_id(id).unwrap().item_count(), 0);
        }
    }

    /// `take/2` remains a write operation: protected/private tables reject a
    /// non-owner without removing the row, while public tables allow it.
    #[test]
    fn take_obeys_table_write_access() {
        for access in [
            AccessMode::Protected,
            AccessMode::Private,
            AccessMode::Public,
        ] {
            let mut reg = new_registry();
            let owner = make_pid(1);
            let other = make_pid(2);
            let mut opts = default_opts();
            opts.access = access;
            let id = reg
                .new_table(
                    atom(&format!("take_access_{access:?}")),
                    opts,
                    owner.clone(),
                )
                .unwrap();
            let tid = id.to_term();
            let object = tuple(vec![int(1), atom("value")]);
            reg.insert(&tid, &owner, object.clone()).unwrap();

            let result = reg.take(&tid, &other, int(1));
            if access == AccessMode::Public {
                assert_eq!(term_to_list(&result.unwrap()).unwrap(), vec![object]);
                assert_eq!(reg.get_by_id(id).unwrap().item_count(), 0);
            } else {
                assert_eq!(result, Err(EtsError::AccessDenied));
                assert_eq!(
                    reg.lookup(&tid, &owner, int(1)).unwrap(),
                    vec_to_list(vec![object]),
                    "a rejected take must leave the row intact"
                );
                assert_eq!(reg.get_by_id(id).unwrap().item_count(), 1);
            }
        }
    }

    // -----------------------------------------------------------------------
    // ets:safe_fixtable/2
    //
    // OTP source: erts/emulator/beam/erl_db.c::ets_safe_fixtable_2 (line 1136).
    // DREAM tracks the observable logical fixation state; snapshot-based
    // traversal does not need storage pinning. Rejects a non-boolean Fix.
    // -----------------------------------------------------------------------

    /// `safe_fixtable/2` with `true` returns `true`.
    #[test]
    fn safe_fixtable_fix_true_returns_true() {
        let mut reg = new_registry();
        let owner = make_pid(1);
        let id = reg
            .new_table(atom("sft_tab"), default_opts(), owner.clone())
            .unwrap();
        let tid = id.to_term();
        let result = reg.safe_fixtable(&tid, &owner, &atom("true")).unwrap();
        assert!(
            matches!(result.view(), ReprView::Atom(a) if a.atom().as_str() == "true"),
            "safe_fixtable(true) must return true, got {result:?}"
        );
    }

    /// `safe_fixtable/2` with `false` returns `true` (unfix is also a no-op).
    #[test]
    fn safe_fixtable_unfix_false_returns_true() {
        let mut reg = new_registry();
        let owner = make_pid(1);
        let id = reg
            .new_table(atom("sft_tab2"), default_opts(), owner.clone())
            .unwrap();
        let tid = id.to_term();
        let result = reg.safe_fixtable(&tid, &owner, &atom("false")).unwrap();
        assert!(
            matches!(result.view(), ReprView::Atom(a) if a.atom().as_str() == "true"),
            "safe_fixtable(false) must return true, got {result:?}"
        );
    }

    #[test]
    fn safe_fixtable_reverse_index_tracks_membership_not_repeated_fix_count() {
        let mut reg = new_registry();
        let owner = make_pid(1);
        let id = reg
            .new_table(atom("sft_counted"), default_opts(), owner.clone())
            .unwrap();
        let tid = id.to_term();

        reg.safe_fixtable(&tid, &owner, &atom("true")).unwrap();
        reg.safe_fixtable(&tid, &owner, &atom("true")).unwrap();
        assert_eq!(
            reg.fixed_tables_by_pid.lock().unwrap().get(&owner).cloned(),
            Some(vec![id]),
            "repeated fixes belong in the per-table count, not the reverse index"
        );

        reg.safe_fixtable(&tid, &owner, &atom("false")).unwrap();
        assert!(table_is_fixed(&reg, id, &owner));
        assert_eq!(
            reg.fixed_tables_by_pid.lock().unwrap().get(&owner).cloned(),
            Some(vec![id]),
            "one remaining fix must retain reverse-index membership"
        );

        reg.safe_fixtable(&tid, &owner, &atom("false")).unwrap();
        assert!(!table_is_fixed(&reg, id, &owner));
        assert!(
            !reg.fixed_tables_by_pid.lock().unwrap().contains_key(&owner),
            "the final unfix must remove the empty process entry"
        );

        // OTP ignores an unbalanced unfix; it must not recreate sparse state.
        reg.safe_fixtable(&tid, &owner, &atom("false")).unwrap();
        assert!(reg.fixed_tables_by_pid.lock().unwrap().is_empty());
    }

    #[test]
    fn delete_prunes_fixation_index_before_a_later_table_is_created() {
        let mut reg = new_registry();
        let owner = make_pid(1);
        let fixer = make_pid(2);
        let mut opts = default_opts();
        opts.access = AccessMode::Public;
        let deleted = reg
            .new_table(atom("sft_deleted"), opts.clone(), owner.clone())
            .unwrap();
        reg.safe_fixtable(&deleted.to_term(), &fixer, &atom("true"))
            .unwrap();

        reg.delete_table(deleted).unwrap();
        assert!(
            !reg.fixed_tables_by_pid.lock().unwrap().contains_key(&fixer),
            "deleting a fixed table must remove its stale reverse-index id"
        );

        let later = reg
            .new_table(atom("sft_later"), opts, owner.clone())
            .unwrap();
        assert_ne!(
            later, deleted,
            "table IDs are monotonic and are not reused after deletion"
        );
        reg.handle_owner_exit(&fixer);
        assert!(
            reg.get_by_id(later).is_some(),
            "a stale fixation entry must never affect a later table"
        );
    }

    #[test]
    fn owner_exit_does_not_lock_unfixed_tables_in_a_large_sparse_registry() {
        use std::sync::mpsc;
        use std::time::Duration;

        let mut reg = new_registry();
        let owner = make_pid(1);
        let exiting_fixer = make_pid(2);
        let surviving_fixer = make_pid(3);
        let mut opts = default_opts();
        opts.access = AccessMode::Public;
        let mut ids = Vec::new();
        for index in 0..256 {
            ids.push(
                reg.new_table(
                    atom(&format!("sft_sparse_{index}")),
                    opts.clone(),
                    owner.clone(),
                )
                .unwrap(),
            );
        }
        let fixed_a = ids[17];
        let fixed_b = ids[199];
        let unrelated = ids[100];
        for id in [fixed_a, fixed_b] {
            reg.safe_fixtable(&id.to_term(), &exiting_fixer, &atom("true"))
                .unwrap();
        }
        reg.safe_fixtable(&unrelated.to_term(), &surviving_fixer, &atom("true"))
            .unwrap();

        assert_eq!(
            reg.fixed_tables_by_pid
                .lock()
                .unwrap()
                .get(&exiting_fixer)
                .map(Vec::as_slice),
            Some([fixed_a, fixed_b].as_slice())
        );

        // Hold an unrelated table's fixation lock. The old all-table sweep
        // cannot complete until this guard drops; sparse cleanup never touches
        // it and therefore completes while the guard is held.
        let unrelated_arc = reg.get_by_id(unrelated).unwrap();
        let unrelated_guard = unrelated_arc.fixation.lock().unwrap();
        let (started_tx, started_rx) = mpsc::channel();
        let (done_tx, done_rx) = mpsc::channel();
        let handle = std::thread::spawn(move || {
            started_tx.send(()).unwrap();
            let transfers_are_empty = reg.handle_owner_exit(&exiting_fixer).is_empty();
            done_tx.send(()).unwrap();
            (reg, transfers_are_empty)
        });
        started_rx.recv().unwrap();
        let completed_without_unrelated_lock = done_rx.recv_timeout(Duration::from_secs(5)).is_ok();
        drop(unrelated_guard);
        let (reg, transfers_are_empty) = handle.join().unwrap();

        assert!(
            completed_without_unrelated_lock,
            "process exit must not acquire fixation locks for unrelated tables"
        );
        assert!(transfers_are_empty);
        assert!(!table_is_fixed(&reg, fixed_a, &owner));
        assert!(!table_is_fixed(&reg, fixed_b, &owner));
        assert!(
            table_is_fixed(&reg, unrelated, &owner),
            "another process's fixation must survive the exiting fixer's cleanup"
        );
        assert_eq!(
            reg.fixed_tables_by_pid
                .lock()
                .unwrap()
                .get(&surviving_fixer)
                .map(Vec::as_slice),
            Some([unrelated].as_slice())
        );
    }

    #[test]
    fn concurrent_fixers_share_one_table_without_losing_sparse_membership() {
        use std::sync::{Barrier, RwLock};

        let mut reg = new_registry();
        let owner = make_pid(1);
        let mut opts = default_opts();
        opts.access = AccessMode::Public;
        let id = reg
            .new_table(atom("sft_concurrent"), opts, owner.clone())
            .unwrap();
        let reg = Arc::new(RwLock::new(reg));
        let fixers: Vec<DreamPid> = (10..18).map(make_pid).collect();
        let barrier = Arc::new(Barrier::new(fixers.len()));
        let mut handles = Vec::new();

        for fixer_id in 10..18 {
            let fixer = make_pid(fixer_id);
            let reg = Arc::clone(&reg);
            let barrier = Arc::clone(&barrier);
            handles.push(std::thread::spawn(move || {
                barrier.wait();
                reg.read()
                    .unwrap()
                    .safe_fixtable(&id.to_term(), &fixer, &atom("true"))
                    .unwrap();
            }));
        }
        for handle in handles {
            handle.join().unwrap();
        }

        {
            let registry = reg.read().unwrap();
            let index = registry.fixed_tables_by_pid.lock().unwrap();
            assert_eq!(index.len(), fixers.len());
            assert!(
                fixers
                    .iter()
                    .all(|pid| index.get(pid).map(Vec::as_slice) == Some([id].as_slice()))
            );
            assert!(table_is_fixed(&registry, id, &owner));
        }

        for fixer in &fixers[..fixers.len() - 1] {
            reg.write().unwrap().handle_owner_exit(fixer);
        }
        assert!(
            table_is_fixed(&reg.read().unwrap(), id, &owner),
            "the final live fixer must keep the shared table fixed"
        );
        reg.write()
            .unwrap()
            .handle_owner_exit(fixers.last().unwrap());
        let registry = reg.read().unwrap();
        assert!(!table_is_fixed(&registry, id, &owner));
        assert!(registry.fixed_tables_by_pid.lock().unwrap().is_empty());
    }

    /// `safe_fixtable/2` with a non-boolean Fix raises badarg.
    ///
    /// OTP: `ets_safe_fixtable_2` line 1162 raises `BADARG` for non-boolean.
    #[test]
    fn safe_fixtable_non_boolean_fix_raises_badarg() {
        let mut reg = new_registry();
        let owner = make_pid(1);
        let id = reg
            .new_table(atom("sft_bad"), default_opts(), owner.clone())
            .unwrap();
        let tid = id.to_term();
        let result = reg.safe_fixtable(&tid, &owner, &int(1));
        assert_eq!(result, Err(EtsError::BadArg));
    }

    // -----------------------------------------------------------------------
    // ets:setopts/2 -- protection and heir options
    //
    // OTP source: erts/emulator/beam/erl_db.c::ets_setopts_2 (line 3146).
    // read_concurrency and decentralized_counters are tested above.
    // -----------------------------------------------------------------------

    /// `setopts/2` can change the protection mode to `private`.
    #[test]
    fn setopts_protection_private_round_trip() {
        let mut reg = new_registry();
        let owner = make_pid(1);
        let id = reg
            .new_table(atom("so_prot"), default_opts(), owner.clone())
            .unwrap();
        let tid = id.to_term();
        let opt = tuple(vec![atom("protection"), atom("private")]);
        reg.setopts(&tid, &owner, &opt).unwrap();
        let info = reg.info_item(&tid, &owner, "protection").unwrap();
        assert!(
            matches!(info.view(), ReprView::Atom(a) if a.atom().as_str() == "private"),
            "protection must be private after setopts, got {info:?}"
        );
    }

    #[test]
    fn setopts_two_element_heir_transfers_silently() {
        let mut reg = new_registry();
        let owner = make_pid(1);
        let heir = make_pid(2);
        let id = reg
            .new_table(atom("so_heir"), default_opts(), owner.clone())
            .unwrap();
        let opt = tuple(vec![atom("heir"), Term::pid(heir.clone())]);
        reg.setopts(&id.to_term(), &owner, &opt).unwrap();

        assert!(reg.handle_owner_exit(&owner).is_empty());
        assert_eq!(*reg.get_by_id(id).unwrap().owner.read().unwrap(), heir);
    }

    /// `setopts/2` by a non-owner returns `AccessDenied`.
    #[test]
    fn setopts_by_non_owner_returns_access_denied() {
        let mut reg = new_registry();
        let owner = make_pid(1);
        let other = make_pid(2);
        let id = reg
            .new_table(atom("so_own"), default_opts(), owner.clone())
            .unwrap();
        let tid = id.to_term();
        let opt = tuple(vec![atom("protection"), atom("public")]);
        let result = reg.setopts(&tid, &other, &opt);
        assert_eq!(result, Err(EtsError::AccessDenied));
    }

    // -----------------------------------------------------------------------
    // ets:match_spec_compile/1 and ets:match_spec_run/2
    //
    // OTP source:
    //   match_spec_compile/1: erts/emulator/beam/erl_db.c::ets_match_spec_compile_1
    //     (line 4591) -- validates and returns an opaque compiled form.
    //   match_spec_run/2: lib/stdlib/src/ets.erl::match_spec_run/2 (line 2296)
    //     delegates to ets_match_spec_run_r_3 BIF
    //     (erts/emulator/beam/erl_db_util.c::ets_match_spec_run_r_3).
    //
    // DREAM: match_spec_compile returns a payload-bearing magic reference that
    // retains validated source. match_spec_run recompiles that source into
    // scheduler-local typed IR before evaluation.
    // -----------------------------------------------------------------------

    /// `match_spec_compile/1` accepts a valid spec and returns an opaque
    /// reference (N5): `is_reference(CMS)` is `true` and `is_compiled_ms(CMS)`
    /// recognises it. OTP 29.0.5 returns a magic ref the same way.
    #[test]
    fn match_spec_compile_valid_spec_returns_reference() {
        let mut reg = new_registry();
        let head = tuple(vec![atom("$1"), atom("_")]);
        let spec = list_term(vec![tuple(vec![
            head,
            Term::nil(),
            list_term(vec![atom("$1")]),
        ])]);
        let compiled = reg.match_spec_compile(&spec).unwrap();
        assert!(
            matches!(compiled.view(), ReprView::Ref(_)),
            "compiled ms must be a reference (is_reference=true), got {compiled:?}"
        );
        assert!(
            reg.is_compiled_ms(&compiled),
            "the minted reference must be recognised as a compiled ms"
        );
        assert!(
            compiled.magic_payload().is_some(),
            "the reference must retain its validated source"
        );
    }

    #[test]
    fn compiled_match_spec_lifetime_follows_its_magic_reference() {
        let mut reg = new_registry();
        let spec = list_term(vec![tuple(vec![
            atom("$1"),
            Term::nil(),
            list_term(vec![atom("$1")]),
        ])]);
        let compiled = reg.match_spec_compile(&spec).unwrap();
        let ReprView::Ref(reference) = compiled.view() else {
            panic!("compiled match spec must be reference-shaped");
        };
        let rehydrated = Term::reference(reference.clone());

        assert!(
            reg.is_compiled_ms(&rehydrated),
            "a payload-less same-session ref reattaches while the source lives"
        );
        let caller = make_pid(1);
        let input = list_term(vec![atom("value")]);
        assert_eq!(
            reg.match_spec_run(&input, &caller, &rehydrated).unwrap(),
            input,
            "the reattached source remains executable"
        );
        assert_eq!(
            reg.compiled_ms
                .lock()
                .expect("compiled match-spec index poisoned")
                .len(),
            1
        );

        drop(compiled);

        assert!(
            !reg.is_compiled_ms(&rehydrated),
            "the rehydrated ref expires with the final payload-bearing term"
        );
        assert_eq!(
            reg.match_spec_run(&input, &caller, &rehydrated),
            Err(EtsError::BadArg)
        );
        assert!(
            reg.compiled_ms
                .lock()
                .expect("compiled match-spec index poisoned")
                .is_empty(),
            "dropping the source removes its weak reattachment entry"
        );
    }

    /// `match_spec_compile/1` rejects a malformed spec with badarg.
    #[test]
    fn match_spec_compile_malformed_spec_raises_badarg() {
        let mut reg = new_registry();
        // A non-list is not a valid spec.
        let result = reg.match_spec_compile(&atom("not_a_list"));
        assert_eq!(result, Err(EtsError::BadArg));
    }

    /// OTP's `dmc_expr` reports `SYSTEM_LIMIT` when its native-stack guard
    /// fires. Direct and cached ETS compiler entry points must preserve that
    /// class instead of folding it into malformed-source `badarg`.
    #[test]
    fn excessive_match_spec_nesting_maps_to_system_limit_across_registry_paths() {
        std::thread::Builder::new()
            .stack_size(16 * 1024 * 1024)
            .spawn(excessive_match_spec_nesting_registry_body)
            .expect("spawn a scheduler-sized test thread")
            .join()
            .expect("system-limit paths must not overflow the test thread");
    }

    #[test]
    fn select_family_validation_precedes_match_spec_compilation() {
        std::thread::Builder::new()
            .stack_size(16 * 1024 * 1024)
            .spawn(select_family_validation_precedence_body)
            .expect("spawn a scheduler-sized test thread")
            .join()
            .expect("precedence paths must not overflow the test thread");
    }

    fn select_family_validation_precedence_body() {
        let owner = make_pid(1);
        let other = make_pid(2);
        let mut reg = new_registry();
        let mut options = default_opts();
        options.access = AccessMode::Private;
        let tid = reg
            .new_table(atom("private_deep_ms"), options, owner.clone())
            .unwrap()
            .to_term();
        let missing = atom("missing_deep_ms_table");
        let source = deeply_nested_match_spec();
        let pattern = deeply_nested_pattern();
        let one = Term::int(1);

        for result in [
            reg.select(&missing, &owner, &source),
            reg.select3(&missing, &owner, &source, &one),
            reg.select_reverse(&missing, &owner, &source),
            reg.select_reverse3(&missing, &owner, &source, &one),
            reg.select_delete(&missing, &owner, &source),
            reg.select_count(&missing, &owner, &source),
            reg.match_delete(&missing, &owner, &pattern),
            reg.match_pattern(&missing, &owner, &pattern),
            reg.match3(&missing, &owner, &pattern, &one),
            reg.match_object(&missing, &owner, &pattern),
            reg.match_object3(&missing, &owner, &pattern, &one),
        ] {
            assert_eq!(result, Err(EtsError::NoSuchTable));
        }

        for result in [
            reg.select(&tid, &other, &source),
            reg.select3(&tid, &other, &source, &one),
            reg.select_reverse(&tid, &other, &source),
            reg.select_reverse3(&tid, &other, &source, &one),
            reg.select_delete(&tid, &other, &source),
            reg.select_count(&tid, &other, &source),
            reg.match_delete(&tid, &other, &pattern),
            reg.match_pattern(&tid, &other, &pattern),
            reg.match3(&tid, &other, &pattern, &one),
            reg.match_object(&tid, &other, &pattern),
            reg.match_object3(&tid, &other, &pattern, &one),
        ] {
            assert_eq!(result, Err(EtsError::AccessDenied));
        }

        let zero = Term::int(0);
        assert_eq!(
            reg.select3(&tid, &owner, &source, &zero),
            Err(EtsError::BadArg)
        );
        assert_eq!(
            reg.select_reverse3(&tid, &owner, &source, &zero),
            Err(EtsError::BadArg)
        );
        assert_eq!(
            reg.match3(&tid, &owner, &pattern, &zero),
            Err(EtsError::BadArg)
        );
        assert_eq!(
            reg.match_object3(&tid, &owner, &pattern, &zero),
            Err(EtsError::BadArg)
        );

        assert_eq!(
            reg.select_replace(&tid, &owner, &key_changing_then_deep_select_replace_spec()),
            Err(EtsError::BadArg),
            "key validation must precede compilation of later clauses"
        );
    }

    fn excessive_match_spec_nesting_registry_body() {
        let owner = make_pid(1);
        let mut reg = new_registry();
        let tid = reg
            .new_table(atom("deep_ms"), default_opts(), owner.clone())
            .unwrap()
            .to_term();
        let source = deeply_nested_match_spec();
        let source_before = source.clone();

        assert_eq!(reg.match_spec_compile(&source), Err(EtsError::SystemLimit));
        assert_eq!(
            reg.select(&tid, &owner, &source),
            Err(EtsError::SystemLimit)
        );
        assert_eq!(
            reg.select3(&tid, &owner, &source, &Term::int(1)),
            Err(EtsError::SystemLimit)
        );
        assert_eq!(
            reg.select_reverse(&tid, &owner, &source),
            Err(EtsError::SystemLimit)
        );
        assert_eq!(
            reg.select_reverse3(&tid, &owner, &source, &Term::int(1)),
            Err(EtsError::SystemLimit)
        );
        assert_eq!(
            reg.select_count(&tid, &owner, &source),
            Err(EtsError::SystemLimit)
        );
        assert_eq!(
            reg.select_delete(&tid, &owner, &source),
            Err(EtsError::SystemLimit)
        );
        assert_eq!(
            reg.select_replace(&tid, &owner, &source),
            Err(EtsError::SystemLimit)
        );
        let replace_source = deeply_nested_select_replace_spec();
        let replace_source_before = replace_source.clone();
        assert_eq!(
            reg.select_replace(&tid, &owner, &replace_source),
            Err(EtsError::SystemLimit),
            "iterative key validation must pass before bounded compilation"
        );
        assert_eq!(
            replace_source, replace_source_before,
            "select_replace compilation must borrow its source"
        );
        let deeply_nested_pattern = deeply_nested_pattern();
        let deeply_nested_pattern_before = deeply_nested_pattern.clone();
        assert_eq!(
            reg.match_delete(&tid, &owner, &deeply_nested_pattern),
            Err(EtsError::SystemLimit)
        );
        assert_eq!(
            deeply_nested_pattern, deeply_nested_pattern_before,
            "derived-spec compilation must borrow the input pattern"
        );
        assert_eq!(
            reg.repair_continuation(&atom("bad_continuation"), &source),
            Err(EtsError::SystemLimit)
        );
        assert_eq!(source, source_before, "compilation must borrow its source");

        let shallow = list_term(vec![tuple(vec![
            atom("_"),
            Term::nil(),
            list_term(vec![atom("true")]),
        ])]);
        assert!(
            reg.match_spec_compile(&shallow).is_ok(),
            "system-limit refusal must not poison the next compilation"
        );
    }

    /// `match_spec_run/2` applies a compiled spec to a list and collects results.
    ///
    /// OTP contract: elements that do not match are excluded; matching elements
    /// return the body value.
    #[test]
    fn match_spec_run_filters_and_returns_body_values() {
        let mut reg = new_registry();
        let caller = make_pid(1);
        // Spec: [{{'$1', _}, [], ['$1']}] -- extract first element of 2-tuples.
        let head = tuple(vec![atom("$1"), atom("_")]);
        let body = list_term(vec![atom("$1")]);
        let spec = list_term(vec![tuple(vec![head, Term::nil(), body])]);
        let compiled = reg.match_spec_compile(&spec).unwrap();

        // List: [{1, a}, {2, b}, not_a_tuple].
        let items = list_term(vec![
            tuple(vec![int(1), atom("a")]),
            tuple(vec![int(2), atom("b")]),
            atom("not_a_tuple"),
        ]);
        let result = reg.match_spec_run(&items, &caller, &compiled).unwrap();
        let list = term_to_list(&result).unwrap();
        // Only the 2-tuples match; we get [1, 2].
        assert_eq!(list.len(), 2, "must return 2 results, got {result:?}");
        assert!(
            matches!(list[0].view(), ReprView::Int(1)),
            "first result must be 1, got {:?}",
            list[0]
        );
        assert!(
            matches!(list[1].view(), ReprView::Int(2)),
            "second result must be 2, got {:?}",
            list[1]
        );
    }

    #[test]
    fn match_spec_run_self_guard_sees_caller_pid() {
        let mut reg = new_registry();
        let caller = make_pid(7);
        let other = make_pid(8);
        let caller_term = Term::pid(caller.clone());

        // OTP 29.0.5:
        //   P = self(),
        //   MS = [{'$1', [{'==',{self},'$1'}], ['$1']}],
        //   ets:match_spec_run([P, OtherPid], ets:match_spec_compile(MS)).
        // returns [P]. `match_spec_run/2` executes in the calling process, so
        // `self/0` is meaningful just like it is for select-family BIFs.
        let head = atom("$1");
        let self_expr = tuple(vec![atom("self")]);
        let guard = tuple(vec![atom("=="), self_expr, atom("$1")]);
        let body = list_term(vec![atom("$1")]);
        let spec = list_term(vec![tuple(vec![head, list_term(vec![guard]), body])]);
        let compiled = reg.match_spec_compile(&spec).unwrap();
        let input = list_term(vec![caller_term.clone(), Term::pid(other)]);

        let result = reg.match_spec_run(&input, &caller, &compiled).unwrap();

        assert_eq!(term_to_list(&result).unwrap(), vec![caller_term]);
    }

    #[test]
    fn match_spec_run_node_body_sees_caller_node() {
        let mut reg = new_registry();
        let caller = make_pid(7);

        // OTP 29.0.5:
        //   MS = [{'$1', [], [{node}]}],
        //   ets:match_spec_run([anything], ets:match_spec_compile(MS)).
        // returns [nonode@nohost] in a non-distributed shell.
        let head = atom("$1");
        let body = list_term(vec![tuple(vec![atom("node")])]);
        let spec = list_term(vec![tuple(vec![head, Term::nil(), body])]);
        let compiled = reg.match_spec_compile(&spec).unwrap();
        let input = list_term(vec![atom("anything")]);

        let result = reg.match_spec_run(&input, &caller, &compiled).unwrap();

        assert_eq!(term_to_list(&result).unwrap(), vec![atom("nonode@nohost")]);
    }

    /// `match_spec_run/2` on an empty list returns an empty list.
    #[test]
    fn match_spec_run_empty_list_returns_empty() {
        let mut reg = new_registry();
        let caller = make_pid(1);
        let head = tuple(vec![atom("_")]);
        let spec = list_term(vec![tuple(vec![
            head,
            Term::nil(),
            list_term(vec![atom("true")]),
        ])]);
        let compiled = reg.match_spec_compile(&spec).unwrap();
        let result = reg
            .match_spec_run(&Term::nil(), &caller, &compiled)
            .unwrap();
        assert!(
            matches!(result.view(), ReprView::Nil),
            "empty list input must return [], got {result:?}"
        );
    }

    /// `match_spec_run/2` with a non-compiled-ms raises badarg.
    #[test]
    fn match_spec_run_invalid_compiled_ms_raises_badarg() {
        let reg = new_registry();
        let caller = make_pid(1);
        let result = reg.match_spec_run(&Term::nil(), &caller, &atom("not_a_compiled_ms"));
        assert_eq!(result, Err(EtsError::BadArg));
    }

    // -----------------------------------------------------------------------
    // ets:repair_continuation/2
    //
    // OTP source: lib/stdlib/src/ets.erl::repair_continuation/2 (line 2348).
    // Re-establishes the match-spec reference in a continuation that has been
    // serialised through ETF (e.g. sent across nodes or stored on disk).
    // DREAM continuations are pure terms with no embedded MSRef, so this is
    // a near-no-op: validate inputs, return continuation unchanged.
    // -----------------------------------------------------------------------

    /// A valid DREAM continuation passes through `repair_continuation` unchanged.
    #[test]
    fn repair_continuation_passes_through_valid_continuation() {
        let mut reg = new_registry();
        let owner = make_pid(1);
        let id = reg
            .new_table(atom("rc_tab"), default_opts(), owner.clone())
            .unwrap();
        let tid = id.to_term();
        for i in 1i64..=5 {
            reg.insert(&tid, &owner, tuple(vec![int(i), int(0)]))
                .unwrap();
        }
        // Build a continuation via select/3 with limit 2.
        let head = tuple(vec![atom("_"), atom("_")]);
        let spec = list_term(vec![tuple(vec![
            head,
            Term::nil(),
            list_term(vec![atom("$_")]),
        ])]);
        let select_result = reg.select3(&tid, &owner, &spec, &Term::int(2)).unwrap();
        // select/3 returns {[...], Continuation}.
        let ReprView::Tuple(pair) = select_result.view() else {
            panic!("select3 must return a tuple, got {select_result:?}");
        };
        let cont = pair[1].clone();

        // repair_continuation with the same spec must return the cont unchanged.
        let repaired = reg.repair_continuation(&cont, &spec).unwrap();
        assert_eq!(
            format!("{:?}", repaired),
            format!("{:?}", cont),
            "repair_continuation must return the continuation unchanged"
        );
    }

    /// `'$end_of_table'` passes through `repair_continuation` unchanged.
    #[test]
    fn repair_continuation_end_of_table_passthrough() {
        let reg = new_registry();
        let head = tuple(vec![atom("_")]);
        let spec = list_term(vec![tuple(vec![
            head,
            Term::nil(),
            list_term(vec![atom("true")]),
        ])]);
        let eot = atom("$end_of_table");
        let result = reg.repair_continuation(&eot, &spec).unwrap();
        assert!(
            matches!(result.view(), ReprView::Atom(a) if a.atom().as_str() == "$end_of_table"),
            "end_of_table must pass through, got {result:?}"
        );
    }

    /// `repair_continuation/2` raises badarg for a malformed continuation.
    #[test]
    fn repair_continuation_malformed_cont_raises_badarg() {
        let reg = new_registry();
        let head = tuple(vec![atom("_")]);
        let spec = list_term(vec![tuple(vec![
            head,
            Term::nil(),
            list_term(vec![atom("true")]),
        ])]);
        let bad_cont = atom("not_a_continuation");
        let result = reg.repair_continuation(&bad_cont, &spec);
        assert_eq!(result, Err(EtsError::BadArg));
    }

    /// `repair_continuation/2` raises badarg for a malformed match-spec.
    #[test]
    fn repair_continuation_bad_ms_raises_badarg() {
        let reg = new_registry();
        // A well-formed DREAM continuation is a 3-tuple
        // {'$dream_ets_cont', RemainingList, Limit}.
        let cont = tuple(vec![atom("$dream_ets_cont"), Term::nil(), int(2)]);
        // A bare atom is not a valid match-spec list; must raise badarg.
        let result = reg.repair_continuation(&cont, &atom("not_a_spec"));
        assert_eq!(result, Err(EtsError::BadArg));
    }

    /// `repair_continuation/2` accepts a COMPILED match-spec ref (the
    /// `ets:match_spec_compile/1` result) as its second argument, not only a
    /// raw spec list. Failing-first: before the fix the code ran
    /// `compile_match_spec` directly on the opaque ref, which rejected it as a
    /// malformed spec and raised badarg. OTP accepts both forms (verified live
    /// on OTP 29.0.5: `ets:repair_continuation(Cont, ets:match_spec_compile(MS))`
    /// succeeds and `ets:select/1` on the result yields the next batch).
    #[test]
    fn repair_continuation_accepts_compiled_ms_ref() {
        let mut reg = new_registry();
        let owner = make_pid(1);
        let id = reg
            .new_table(atom("rc_cms_tab"), default_opts(), owner.clone())
            .unwrap();
        let tid = id.to_term();
        for i in 1i64..=5 {
            reg.insert(&tid, &owner, tuple(vec![int(i), int(0)]))
                .unwrap();
        }
        let head = tuple(vec![atom("$1"), atom("$2")]);
        let spec = list_term(vec![tuple(vec![
            head,
            Term::nil(),
            list_term(vec![atom("$_")]),
        ])]);
        let select_result = reg.select3(&tid, &owner, &spec, &Term::int(2)).unwrap();
        let ReprView::Tuple(pair) = select_result.view() else {
            panic!("select3 must return a tuple, got {select_result:?}");
        };
        let cont = pair[1].clone();

        // Compile the same spec into an opaque ref and repair with THAT.
        let compiled = reg.match_spec_compile(&spec).unwrap();
        assert!(
            reg.is_compiled_ms(&compiled),
            "match_spec_compile must yield a compiled-MS ref"
        );
        let repaired = reg
            .repair_continuation(&cont, &compiled)
            .expect("repair_continuation must accept a compiled-MS ref");
        assert_eq!(
            format!("{repaired:?}"),
            format!("{cont:?}"),
            "repair_continuation must return the continuation unchanged"
        );
    }

    // -----------------------------------------------------------------------
    // ets:info(T, name) + by-name access for UNNAMED tables.
    //
    // OTP `ets:new(myname, [])` (no `named_table`) records `myname` as the
    // table's creation-name: `ets:info(T, name)` returns `myname`, BUT the
    // name is NOT registered for by-name access -- `ets:lookup(myname, K)` and
    // `myname ! ...` fail. The creation-name is METADATA; the by-name LOOKUP
    // registry (`self.named`) is populated only for `named_table`. Verified
    // live on OTP 29.0.5. (This is the metadata-vs-lookup-registry distinction
    // a prior fix conflated, which broke mnesia by registering unnamed-table
    // creation-names in the global by-name index.)
    // -----------------------------------------------------------------------

    /// An UNNAMED table records its `ets:new/2` creation-name as the
    /// `ets:info(T, name)` value. Failing-first: before the fix an unnamed
    /// table stored `name = None`, so `ets:info(T, name)` reported `undefined`.
    #[test]
    fn unnamed_table_info_name_returns_creation_name() {
        let mut reg = new_registry();
        let owner = make_pid(1);
        let id = reg
            .new_table(atom("myname"), default_opts(), owner.clone())
            .unwrap();
        let tid = id.to_term();
        let name = reg.info_item(&tid, &owner, "name").unwrap();
        assert!(
            matches!(name.view(), ReprView::Atom(a) if a.atom().as_str() == "myname"),
            "ets:info(T, name) for an unnamed ets:new(myname, []) must be `myname`, got {name:?}"
        );
    }

    /// An UNNAMED table is NOT reachable by its creation-name: the by-name
    /// LOOKUP registry stays empty for it, so resolving the bare name atom
    /// raises (OTP: `ets:lookup(myname, K)` on the unnamed table is badarg).
    /// Guards against the prior regression that registered unnamed-table names
    /// in the global by-name index.
    #[test]
    fn unnamed_table_is_not_by_name_accessible() {
        let mut reg = new_registry();
        let owner = make_pid(1);
        reg.new_table(atom("myname"), default_opts(), owner.clone())
            .unwrap();
        // The by-name index must not carry the unnamed table's creation-name.
        assert!(
            reg.get_by_name("myname").is_none(),
            "unnamed table must not be registered for by-name lookup"
        );
        // Resolving the bare name atom must fail (no such named table).
        let result = reg.lookup(&atom("myname"), &owner, int(1));
        assert_eq!(
            result,
            Err(EtsError::NoSuchTable),
            "lookup by the creation-name atom must fail for an unnamed table"
        );
    }

    /// Two UNNAMED tables sharing a creation-name coexist, and deleting one
    /// does not evict a genuinely-named table that shares that name. This is
    /// the exact shape that broke mnesia: mnesia creates many unnamed tables,
    /// several sharing a first-arg name with a real named table.
    #[test]
    fn unnamed_tables_sharing_name_do_not_corrupt_named_index() {
        let mut reg = new_registry();
        let owner = make_pid(1);
        // A genuinely-named table claims `shared` in the by-name index.
        let mut named_opts = default_opts();
        named_opts.named_table = true;
        let named_id = reg
            .new_table(atom("shared"), named_opts, owner.clone())
            .unwrap();
        // Two unnamed tables created with the SAME first-arg name.
        let u1 = reg
            .new_table(atom("shared"), default_opts(), owner.clone())
            .unwrap();
        let u2 = reg
            .new_table(atom("shared"), default_opts(), owner.clone())
            .unwrap();
        // The by-name index still resolves to the named table only.
        assert!(reg.get_by_name("shared").is_some());
        // Deleting an unnamed table must NOT evict the named table's index entry.
        reg.delete_table(u1).unwrap();
        reg.delete_table(u2).unwrap();
        assert!(
            reg.get_by_name("shared").is_some(),
            "deleting unnamed tables must not evict the named table from the by-name index"
        );
        // And the named table is still resolvable by name.
        assert!(reg.get_by_id(named_id).is_some());
    }

    // -----------------------------------------------------------------------
    // ets:select_reverse/2,3,1
    //
    // OTP source: lib/stdlib/src/ets.erl lines 1932-2003 (NIF stubs).
    // Semantics probed live on OTP 29.0.5:
    //
    //   T = ets:new(t, [ordered_set]),
    //   ets:insert(T, [{1,a},{2,b},{3,c},{4,d},{5,e}]),
    //   MS = [{{$1,$2},[],[$_]}],
    //   ets:select_reverse(T, MS)
    //   => [{5,e},{4,d},{3,c},{2,b},{1,a}]
    //
    //   {Batch, Cont} = ets:select_reverse(T, MS, 2),
    //   Batch = [{5,e},{4,d}]
    //   ets:select_reverse(Cont) => {[{3,c},{2,b}], Cont2}
    //   ets:select_reverse(Cont2) => {[{1,a}], '$end_of_table'}
    //
    //   For set/bag: select_reverse returns the same result as select.
    // -----------------------------------------------------------------------

    /// Build a `'$_'` match-all spec for 2-tuple objects.
    fn match_all_spec_2() -> Term {
        let head = tuple(vec![atom("$1"), atom("$2")]);
        list_term(vec![tuple(vec![
            head,
            Term::nil(),
            list_term(vec![atom("$_")]),
        ])])
    }

    /// `select_reverse/2` on `ordered_set` returns objects in descending key
    /// order.
    ///
    /// Probed live on OTP 29.0.5 (session above):
    ///   `ets:select_reverse(T, MS)` = `[{5,e},{4,d},{3,c},{2,b},{1,a}]`
    #[test]
    fn select_reverse_ordered_set_descending_key_order() {
        let mut reg = new_registry();
        let owner = make_pid(1);
        let tid = ordered_set_table(&mut reg, &owner);
        for i in 1i64..=5 {
            reg.insert(&tid, &owner, tuple(vec![int(i), int(i * 10)]))
                .unwrap();
        }
        let spec = match_all_spec_2();
        let result = reg.select_reverse(&tid, &owner, &spec).unwrap();
        let list = term_to_list(&result).unwrap();
        assert_eq!(list.len(), 5, "must return all 5 objects");
        // Keys must be in descending order: 5,4,3,2,1.
        for (idx, expected_key) in [5i64, 4, 3, 2, 1].iter().enumerate() {
            let ReprView::Tuple(elems) = list[idx].view() else {
                panic!("expected tuple at index {idx}");
            };
            assert!(
                matches!(elems[0].view(), ReprView::Int(k) if k == *expected_key),
                "expected key {expected_key} at position {idx}, got {:?}",
                elems[0]
            );
        }
    }

    /// `select_reverse/2` on `set` returns the same set of objects as
    /// `select/2` (order may differ, but both return exactly the same objects).
    ///
    /// OTP doc: "For all other table types, the return value is identical to
    /// that of `select/2`." (lib/stdlib/src/ets.erl:1941-1944)
    #[test]
    fn select_reverse_set_same_objects_as_select() {
        let mut reg = new_registry();
        let owner = make_pid(1);
        let id = reg
            .new_table(atom("sr_set"), default_opts(), owner.clone())
            .unwrap();
        let tid = id.to_term();
        for i in 1i64..=5 {
            reg.insert(&tid, &owner, tuple(vec![int(i), int(i * 10)]))
                .unwrap();
        }
        let spec = match_all_spec_2();
        let fwd = reg.select(&tid, &owner, &spec).unwrap();
        let rev = reg.select_reverse(&tid, &owner, &spec).unwrap();
        // Same multiset of objects (sort both by key to compare).
        let mut fwd_list = term_to_list(&fwd).unwrap();
        let mut rev_list = term_to_list(&rev).unwrap();
        assert_eq!(fwd_list.len(), rev_list.len());
        fwd_list.sort();
        rev_list.sort();
        assert_eq!(
            fwd_list, rev_list,
            "set: select_reverse must return same objects as select"
        );
    }

    /// `select_reverse/2` on an empty `ordered_set` returns `[]`.
    ///
    /// OTP returns an empty list, not `'$end_of_table'` (which is only for /3).
    #[test]
    fn select_reverse_empty_ordered_set_returns_nil() {
        let mut reg = new_registry();
        let owner = make_pid(1);
        let tid = ordered_set_table(&mut reg, &owner);
        let spec = match_all_spec_2();
        let result = reg.select_reverse(&tid, &owner, &spec).unwrap();
        assert!(
            matches!(result.view(), ReprView::Nil),
            "empty table must return [], got {result:?}"
        );
    }

    /// `select_reverse/3` on `ordered_set` pages in descending key order.
    ///
    /// Probed live on OTP 29.0.5 (session above): 5-element ordered_set,
    /// limit=2 -> `{[{5,e},{4,d}], Cont}`, then `{[{3,c},{2,b}], Cont2}`,
    /// then `{[{1,a}], '$end_of_table'}`.
    #[test]
    fn select_reverse3_ordered_set_paginates_descending() {
        let mut reg = new_registry();
        let owner = make_pid(1);
        let tid = ordered_set_table(&mut reg, &owner);
        for i in 1i64..=5 {
            reg.insert(&tid, &owner, tuple(vec![int(i), int(i * 10)]))
                .unwrap();
        }
        let spec = match_all_spec_2();

        // Page 1: limit 2 -> [{5,50},{4,40}] + Cont1.
        let page1 = reg
            .select_reverse3(&tid, &owner, &spec, &Term::int(2))
            .unwrap();
        let ReprView::Tuple(p1_elems) = page1.view() else {
            panic!("page1 must be a {{Batch, Cont}} tuple, got {page1:?}");
        };
        assert_eq!(p1_elems.len(), 2, "must be {{Batch, Cont}}");
        let p1_batch = term_to_list(&p1_elems[0]).unwrap();
        assert_eq!(p1_batch.len(), 2);
        assert!(
            matches!(p1_batch[0].view(), ReprView::Tuple(e) if matches!(e[0].view(), ReprView::Int(5))),
            "first object in page1 must have key 5, got {:?}",
            p1_batch[0]
        );
        assert!(
            matches!(p1_batch[1].view(), ReprView::Tuple(e) if matches!(e[0].view(), ReprView::Int(4))),
            "second object in page1 must have key 4, got {:?}",
            p1_batch[1]
        );

        // Page 2: continue -> [{3,30},{2,20}] + Cont2.
        let cont1 = p1_elems[1].clone();
        let page2 = reg.select_reverse_continue(&cont1).unwrap();
        let ReprView::Tuple(p2_elems) = page2.view() else {
            panic!("page2 must be a tuple");
        };
        let p2_batch = term_to_list(&p2_elems[0]).unwrap();
        assert_eq!(p2_batch.len(), 2);
        assert!(
            matches!(p2_batch[0].view(), ReprView::Tuple(e) if matches!(e[0].view(), ReprView::Int(3)))
        );
        assert!(
            matches!(p2_batch[1].view(), ReprView::Tuple(e) if matches!(e[0].view(), ReprView::Int(2)))
        );

        // Page 3 (last, short): continue -> [{1,10}] + '$end_of_table'.
        let cont2 = p2_elems[1].clone();
        let page3 = reg.select_reverse_continue(&cont2).unwrap();
        let ReprView::Tuple(p3_elems) = page3.view() else {
            panic!("page3 must be a tuple");
        };
        let p3_batch = term_to_list(&p3_elems[0]).unwrap();
        assert_eq!(p3_batch.len(), 1);
        assert!(
            matches!(p3_batch[0].view(), ReprView::Tuple(e) if matches!(e[0].view(), ReprView::Int(1)))
        );
        // Continuation slot must be '$end_of_table' (short last page).
        assert!(
            matches!(p3_elems[1].view(), ReprView::Atom(a) if a.atom().as_str() == "$end_of_table"),
            "last page continuation must be $end_of_table, got {:?}",
            p3_elems[1]
        );
    }

    /// `select_reverse/3` with limit covering all items returns short page +
    /// `'$end_of_table'` continuation.
    ///
    /// Probed live on OTP 29.0.5:
    ///   `ets:select_reverse(T, MS, 100)` = `{[{5,e},...,{1,a}], '$end_of_table'}`
    #[test]
    fn select_reverse3_limit_covers_all_returns_eot_continuation() {
        let mut reg = new_registry();
        let owner = make_pid(1);
        let tid = ordered_set_table(&mut reg, &owner);
        for i in 1i64..=5 {
            reg.insert(&tid, &owner, tuple(vec![int(i), int(i * 10)]))
                .unwrap();
        }
        let spec = match_all_spec_2();
        let result = reg
            .select_reverse3(&tid, &owner, &spec, &Term::int(100))
            .unwrap();
        let ReprView::Tuple(elems) = result.view() else {
            panic!("must be a tuple");
        };
        let batch = term_to_list(&elems[0]).unwrap();
        assert_eq!(batch.len(), 5);
        assert!(
            matches!(elems[1].view(), ReprView::Atom(a) if a.atom().as_str() == "$end_of_table"),
            "short page: continuation must be $end_of_table"
        );
    }

    /// `select_reverse/3` on an empty table returns `'$end_of_table'` (not
    /// `{[], Cont}`).
    ///
    /// OTP: `select/3` and `select_reverse/3` both return `'$end_of_table'`
    /// when nothing matches (not `{[], continuation}`).
    #[test]
    fn select_reverse3_empty_table_returns_eot() {
        let mut reg = new_registry();
        let owner = make_pid(1);
        let tid = ordered_set_table(&mut reg, &owner);
        let spec = match_all_spec_2();
        let result = reg
            .select_reverse3(&tid, &owner, &spec, &Term::int(10))
            .unwrap();
        assert!(
            matches!(result.view(), ReprView::Atom(a) if a.atom().as_str() == "$end_of_table"),
            "empty table must return $end_of_table, got {result:?}"
        );
    }

    /// `select_reverse/3` with a non-positive limit raises badarg.
    #[test]
    fn select_reverse3_nonpositive_limit_raises_badarg() {
        let mut reg = new_registry();
        let owner = make_pid(1);
        let tid = ordered_set_table(&mut reg, &owner);
        let spec = match_all_spec_2();
        assert_eq!(
            reg.select_reverse3(&tid, &owner, &spec, &Term::int(0)),
            Err(EtsError::BadArg)
        );
        assert_eq!(
            reg.select_reverse3(&tid, &owner, &spec, &Term::int(-1)),
            Err(EtsError::BadArg)
        );
    }

    // -----------------------------------------------------------------------
    // ets:slot/2
    //
    // OTP source: lib/stdlib/src/ets.erl:2048-2054; erl_db.c::ets_slot_2 (3739).
    //
    // Semantics probed live on OTP 29.0.5:
    //
    //   ordered_set with [{1,a},{2,b},{3,c}]:
    //     slot(T, 0) = [{1,a}], slot(T, 1) = [{2,b}], slot(T, 2) = [{3,c}]
    //     slot(T, 3) = '$end_of_table'
    //
    //   For hash-backed tables: DREAM uses virtual slots (one per key).
    //   slot(T, key_count) = '$end_of_table'; slot(T, >key_count) = badarg.
    //   A non-integer or negative slot raises badarg.
    // -----------------------------------------------------------------------

    /// `slot/2` on `ordered_set`: slot I returns the I-th object in ascending
    /// key order.
    ///
    /// Probed live on OTP 29.0.5:
    ///   ordered_set [{1,a},{2,b},{3,c}] -> slot 0=[{1,a}], 1=[{2,b}], 2=[{3,c}]
    #[test]
    fn slot_ordered_set_returns_ith_object_in_key_order() {
        let mut reg = new_registry();
        let owner = make_pid(1);
        let tid = ordered_set_table(&mut reg, &owner);
        reg.insert(&tid, &owner, tuple(vec![int(1), atom("a")]))
            .unwrap();
        reg.insert(&tid, &owner, tuple(vec![int(2), atom("b")]))
            .unwrap();
        reg.insert(&tid, &owner, tuple(vec![int(3), atom("c")]))
            .unwrap();

        let s0 = reg.slot(&tid, &owner, &int(0)).unwrap();
        let s1 = reg.slot(&tid, &owner, &int(1)).unwrap();
        let s2 = reg.slot(&tid, &owner, &int(2)).unwrap();

        // Each slot must be a list with one object.
        let objs0 = term_to_list(&s0).unwrap();
        assert_eq!(objs0.len(), 1);
        assert!(
            matches!(objs0[0].view(), ReprView::Tuple(e) if matches!(e[0].view(), ReprView::Int(1))),
            "slot 0 must be {{1, a}}, got {:?}",
            objs0[0]
        );

        let objs1 = term_to_list(&s1).unwrap();
        assert_eq!(objs1.len(), 1);
        assert!(
            matches!(objs1[0].view(), ReprView::Tuple(e) if matches!(e[0].view(), ReprView::Int(2))),
            "slot 1 must be {{2, b}}, got {:?}",
            objs1[0]
        );

        let objs2 = term_to_list(&s2).unwrap();
        assert_eq!(objs2.len(), 1);
        assert!(
            matches!(objs2[0].view(), ReprView::Tuple(e) if matches!(e[0].view(), ReprView::Int(3))),
            "slot 2 must be {{3, c}}, got {:?}",
            objs2[0]
        );
    }

    /// `slot/2` on `ordered_set` at slot == size returns `'$end_of_table'`.
    ///
    /// Probed live on OTP 29.0.5:
    ///   ordered_set [{1,a},{2,b},{3,c}] -> slot(T, 3) = '$end_of_table'
    #[test]
    fn slot_ordered_set_at_size_returns_end_of_table() {
        let mut reg = new_registry();
        let owner = make_pid(1);
        let tid = ordered_set_table(&mut reg, &owner);
        reg.insert(&tid, &owner, tuple(vec![int(1), atom("a")]))
            .unwrap();
        reg.insert(&tid, &owner, tuple(vec![int(2), atom("b")]))
            .unwrap();
        reg.insert(&tid, &owner, tuple(vec![int(3), atom("c")]))
            .unwrap();

        let result = reg.slot(&tid, &owner, &int(3)).unwrap();
        assert!(
            matches!(result.view(), ReprView::Atom(a) if a.atom().as_str() == "$end_of_table"),
            "slot at size must return $end_of_table, got {result:?}"
        );
    }

    /// `slot/2` on `ordered_set` past the sentinel raises badarg.
    ///
    /// OTP source: `erl_db_tree.c::db_slot_tree_common` (line 1157):
    /// `slot > NITEMS_CENTRALIZED(tbl)` -> `DB_ERROR_BADPARAM`.
    #[test]
    fn slot_ordered_set_past_sentinel_raises_badarg() {
        let mut reg = new_registry();
        let owner = make_pid(1);
        let tid = ordered_set_table(&mut reg, &owner);
        reg.insert(&tid, &owner, tuple(vec![int(1), atom("a")]))
            .unwrap();
        // slot 2 (past size=1's sentinel of slot 1) -> badarg.
        assert_eq!(
            reg.slot(&tid, &owner, &int(2)),
            Err(EtsError::BadArg),
            "slot past sentinel must raise badarg"
        );
    }

    /// `slot/2` on `ordered_set`: empty table slot 0 = `'$end_of_table'`.
    ///
    /// OTP: empty table has 0 items; slot(T, 0) = `'$end_of_table'`.
    #[test]
    fn slot_ordered_set_empty_slot_zero_returns_eot() {
        let mut reg = new_registry();
        let owner = make_pid(1);
        let tid = ordered_set_table(&mut reg, &owner);
        let result = reg.slot(&tid, &owner, &int(0)).unwrap();
        assert!(
            matches!(result.view(), ReprView::Atom(a) if a.atom().as_str() == "$end_of_table"),
            "empty table slot 0 must return $end_of_table, got {result:?}"
        );
    }

    /// `slot/2` on `set` (hash) table returns all objects across virtual slots.
    ///
    /// DREAM's virtual-slot model: each distinct key maps to one slot.
    /// Traversing slots 0..key_count-1 covers all objects; slot key_count
    /// returns `'$end_of_table'`. All objects must be present in some slot.
    #[test]
    fn slot_set_traversal_covers_all_objects() {
        let mut reg = new_registry();
        let owner = make_pid(1);
        let id = reg
            .new_table(atom("slot_set"), default_opts(), owner.clone())
            .unwrap();
        let tid = id.to_term();
        for i in 1i64..=5 {
            reg.insert(&tid, &owner, tuple(vec![int(i), int(i * 10)]))
                .unwrap();
        }
        // Traverse all slots until '$end_of_table'; collect all objects.
        let mut all_objects: Vec<Term> = Vec::new();
        let mut slot_idx = 0i64;
        loop {
            let result = reg.slot(&tid, &owner, &int(slot_idx)).unwrap();
            match result.view() {
                ReprView::Atom(a) if a.atom().as_str() == "$end_of_table" => break,
                _ => {
                    let objs = term_to_list(&result).unwrap();
                    all_objects.extend(objs);
                    slot_idx += 1;
                }
            }
        }
        assert_eq!(
            all_objects.len(),
            5,
            "slot traversal must cover all 5 objects"
        );
        assert_eq!(
            slot_idx, 5,
            "must have visited 5 virtual slots (one per key)"
        );
    }

    /// `slot/2` on a `bag` table: all objects for a key are in the same slot.
    ///
    /// For `bag` with key 1 having two objects, virtual slot(T, bag_key_1_slot_idx)
    /// returns both objects.
    #[test]
    fn slot_bag_multi_object_key_in_single_slot() {
        let mut reg = new_registry();
        let owner = make_pid(1);
        let mut opts = default_opts();
        opts.table_type = crate::table::TableType::Bag;
        let id = reg
            .new_table(atom("slot_bag"), opts, owner.clone())
            .unwrap();
        let tid = id.to_term();
        reg.insert(&tid, &owner, tuple(vec![int(1), atom("a")]))
            .unwrap();
        reg.insert(&tid, &owner, tuple(vec![int(1), atom("b")]))
            .unwrap();
        reg.insert(&tid, &owner, tuple(vec![int(2), atom("c")]))
            .unwrap();

        // Traverse all slots and collect objects.
        let mut all_objects: Vec<Term> = Vec::new();
        let mut slot_idx = 0i64;
        loop {
            let result = reg.slot(&tid, &owner, &int(slot_idx)).unwrap();
            match result.view() {
                ReprView::Atom(a) if a.atom().as_str() == "$end_of_table" => break,
                _ => {
                    let objs = term_to_list(&result).unwrap();
                    all_objects.extend(objs);
                    slot_idx += 1;
                }
            }
        }
        // 3 objects total, 2 virtual slots (keys 1 and 2).
        assert_eq!(all_objects.len(), 3, "must cover all 3 objects");
        assert_eq!(
            slot_idx, 2,
            "bag with 2 distinct keys must have 2 virtual slots"
        );
    }

    /// `slot/2` with a non-integer argument raises badarg.
    ///
    /// OTP source: `erl_db.c::ets_slot_2` -> `erl_db_hash.c::db_slot_hash`
    /// (line 1741): `is_not_small(slot_term)` -> `DB_ERROR_BADPARAM`.
    #[test]
    fn slot_non_integer_slot_raises_badarg() {
        let mut reg = new_registry();
        let owner = make_pid(1);
        let id = reg
            .new_table(atom("slot_badarg"), default_opts(), owner.clone())
            .unwrap();
        let tid = id.to_term();
        assert_eq!(
            reg.slot(&tid, &owner, &atom("not_a_number")),
            Err(EtsError::BadArg)
        );
    }

    /// `slot/2` with a negative integer raises badarg.
    ///
    /// OTP source: `db_slot_hash` / `db_slot_tree_common`: `slot < 0` ->
    /// `DB_ERROR_BADPARAM`.
    #[test]
    fn slot_negative_slot_raises_badarg() {
        let mut reg = new_registry();
        let owner = make_pid(1);
        let id = reg
            .new_table(atom("slot_neg"), default_opts(), owner.clone())
            .unwrap();
        let tid = id.to_term();
        assert_eq!(reg.slot(&tid, &owner, &int(-1)), Err(EtsError::BadArg));
    }
}
