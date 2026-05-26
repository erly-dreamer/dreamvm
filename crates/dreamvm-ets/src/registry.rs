//! ETS table registry: creation, lookup by id/name, destruction, and BIF dispatch.
//!
//! `EtsRegistry` is the per-VM-node table of all live ETS tables. It owns:
//! - Table creation (`new` / `ets:new/2` semantics).
//! - Table lookup by `TableId` (numeric) or by name atom (for named tables).
//! - Table destruction (`ets:delete/1`).
//! - BIF implementations for `insert`, `lookup`, `delete`, `member`, `info`,
//!   `select`, `match_object`, `give_away`, and friends.
//!
//! # Design
//!
//! `EtsRegistry` holds `Arc<RwLock<Table>>` entries so that callers can get
//! an Arc reference and then drop the registry lock before acquiring the
//! per-table lock. This avoids holding the registry lock for the duration of
//! a table scan (which could be long).
//!
//! OTP source: `erts/emulator/beam/erl_db.c` -- `erts_db_table_alloc` (new),
//! `erts_db_table_get` (lookup), `erts_db_table_free` (delete).

use std::collections::HashMap;
use std::sync::{Arc, RwLock};

use dreamvm_term::{Repr, Term};
use erly_symbols::Pid as ErlPid;

use crate::error::EtsError;
use crate::match_spec::{compile_match_spec, term_to_list, vec_to_list};
use crate::owner_exit::EtsOwnerExitHook;
use crate::table::{AccessMode, HeirConfig, Table, TableOptions, TableType, atom_term, pid_term};

// ---------------------------------------------------------------------------
// TableId
// ---------------------------------------------------------------------------

/// An opaque ETS table identifier.
///
/// Assigned by `EtsRegistry::new_table` as a monotonically increasing integer.
/// Encoded as a `Term::Int` when returned to Erlang code; the VM never creates
/// a `TableId` from an untrusted integer at v0.3 (single-tenant trust model).
///
/// OTP source: `erts/emulator/beam/erl_db.c` -- `make_tid` produces a small
/// integer tagged as a reference; DREAM v0.3 uses a plain integer for
/// simplicity.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct TableId(pub u64);

impl TableId {
    /// Convert to the `Term` representation returned to Erlang.
    ///
    /// OTP encodes the TID as an Erlang reference at v0.3+ (OTP 27+). DREAM
    /// v0.3 encodes it as a plain integer for implementation simplicity; this
    /// is an internal representation and does not affect ETS correctness.
    pub fn to_term(self) -> Term {
        Term(Repr::Int(self.0 as i64))
    }

    /// Parse a `TableId` from a `Term`.
    ///
    /// Returns `None` if the term is not a non-negative integer.
    pub fn from_term(t: &Term) -> Option<Self> {
        if let Repr::Int(n) = &t.0
            && *n >= 0
        {
            return Some(Self(*n as u64));
        }
        None
    }
}

// ---------------------------------------------------------------------------
// EtsRegistry
// ---------------------------------------------------------------------------

/// The per-VM ETS table registry.
///
/// All ETS operations go through here. At v0.3 this is not thread-safe at
/// the registry level (no concurrent scheduler); the table-level `RwLock`
/// is the concurrency primitive for table operations within a scheduler slot.
pub struct EtsRegistry {
    /// All live tables, keyed by `TableId`.
    tables: HashMap<TableId, Arc<RwLock<Table>>>,
    /// Named table index: atom name -> TableId.
    ///
    /// Only populated for tables created with `named_table` option.
    named: HashMap<String, TableId>,
    /// Monotonically increasing ID counter.
    next_id: u64,
}

impl EtsRegistry {
    /// Create an empty registry.
    pub fn new() -> Self {
        Self {
            tables: HashMap::new(),
            named: HashMap::new(),
            next_id: 1,
        }
    }

    // -----------------------------------------------------------------------
    // ets:new/2 -- table creation
    // -----------------------------------------------------------------------

    /// Create a new ETS table.
    ///
    /// `name` is the atom name of the table (always required by OTP `ets:new/2`;
    /// the name is used as the identifier only if `named_table` is in `opts`).
    ///
    /// Returns the `TableId` on success.
    ///
    /// OTP source: `erts/emulator/beam/erl_db.c::ets_new_2` (lines 1100-1200).
    pub fn new_table(
        &mut self,
        name: Term,
        opts: TableOptions,
        owner: ErlPid,
    ) -> Result<TableId, EtsError> {
        // Check for named_table conflict.
        if opts.named_table {
            let name_str = atom_name_str(&name).ok_or(EtsError::BadArg)?;
            if self.named.contains_key(&name_str) {
                return Err(EtsError::AlreadyExists);
            }
        }

        let id = TableId(self.next_id);
        self.next_id += 1;

        let name_term = if opts.named_table {
            Some(name.clone())
        } else {
            None
        };
        let table = Table::new(id.0, name_term, owner, opts.clone());
        let arc = Arc::new(RwLock::new(table));

        if opts.named_table {
            let name_str = atom_name_str(&name).unwrap();
            self.named.insert(name_str, id);
        }
        self.tables.insert(id, arc);
        Ok(id)
    }

    // -----------------------------------------------------------------------
    // Lookup by ID or name
    // -----------------------------------------------------------------------

    /// Look up a table by `TableId`.
    ///
    /// OTP source: `erts_db_table_get` in `erl_db.c`.
    pub fn get_by_id(&self, id: TableId) -> Option<Arc<RwLock<Table>>> {
        self.tables.get(&id).cloned()
    }

    /// Look up a table by name atom string.
    pub fn get_by_name(&self, name: &str) -> Option<Arc<RwLock<Table>>> {
        let id = self.named.get(name)?;
        self.tables.get(id).cloned()
    }

    /// Resolve a `Term` to an `Arc<RwLock<Table>>`.
    ///
    /// Accepts either a `TableId` integer or (for named tables) an atom name.
    pub fn resolve(&self, tid_term: &Term) -> Result<Arc<RwLock<Table>>, EtsError> {
        // Try numeric TableId first.
        if let Some(id) = TableId::from_term(tid_term) {
            return self.get_by_id(id).ok_or(EtsError::NoSuchTable);
        }
        // Try named table lookup via atom.
        if let Some(name) = atom_name_str(tid_term) {
            return self.get_by_name(&name).ok_or(EtsError::NoSuchTable);
        }
        Err(EtsError::NoSuchTable)
    }

    // -----------------------------------------------------------------------
    // ets:delete/1 -- destroy a table
    // -----------------------------------------------------------------------

    /// Destroy a table, removing it from the registry.
    ///
    /// OTP source: `erts/emulator/beam/erl_db.c::ets_delete_1`.
    pub fn delete_table(&mut self, id: TableId) -> Result<(), EtsError> {
        let arc = self.tables.remove(&id).ok_or(EtsError::NoSuchTable)?;
        // Remove from named index if applicable.
        let table = arc.read().unwrap();
        if let Some(name) = &table.name
            && let Some(s) = atom_name_str(name)
        {
            self.named.remove(&s);
        }
        Ok(())
    }

    /// Destroy a table, checking that the caller is allowed to do so.
    ///
    /// Per OTP semantics: `ets:delete/1` (table-destroy) is restricted to
    /// the owner process regardless of the table's `protection` setting.
    /// A non-owner attempting to destroy even a `public` table receives
    /// `error:badarg` (OTP 28.3).
    ///
    /// OTP source: `erts/emulator/beam/erl_db.c::ets_delete_1` --
    /// `erts_db_process2tab` enforces owner check before `erts_db_table_free`.
    pub fn delete(&mut self, tid: &Term, caller: &ErlPid) -> Result<Term, EtsError> {
        let arc = self.resolve(tid)?;
        {
            // Owner check: only the table owner may destroy it.
            let t = arc.read().unwrap();
            if &t.owner != caller {
                return Err(EtsError::AccessDenied);
            }
        }
        // Resolve the numeric id for delete_table.
        let id = {
            let t = arc.read().unwrap();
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
    pub fn handle_owner_exit(&mut self, owner: &ErlPid) -> Vec<(ErlPid, Term)> {
        let owned_ids: Vec<TableId> = self
            .tables
            .iter()
            .filter(|(_, arc)| {
                let t = arc.read().unwrap();
                &t.owner == owner
            })
            .map(|(id, _)| *id)
            .collect();

        let mut transfers = Vec::new();

        for id in owned_ids {
            let heir_config = {
                let arc = self.tables.get(&id).unwrap();
                let t = arc.read().unwrap();
                t.options.heir.clone()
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
                        let mut t = arc.write().unwrap();
                        t.owner = heir_pid.clone();
                    }
                    // Build the ETS-TRANSFER message:
                    // {'ETS-TRANSFER', TableId, FromPid, HeirData}
                    let msg = ets_transfer_msg(id, owner.clone(), data);
                    transfers.push((heir_pid, msg));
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
    pub fn give_away(
        &self,
        tid: &Term,
        caller: &ErlPid,
        new_owner: ErlPid,
        gift_data: Term,
    ) -> Result<Term, EtsError> {
        let arc = self.resolve(tid)?;
        let id = {
            let t = arc.read().unwrap();
            // Access check: only the owner can give away.
            if &t.owner != caller {
                return Err(EtsError::AccessDenied);
            }
            TableId(t.id)
        };
        {
            let mut t = arc.write().unwrap();
            t.owner = new_owner.clone();
        }
        let msg = ets_transfer_msg(id, caller.clone(), gift_data);
        Ok(msg)
    }

    // -----------------------------------------------------------------------
    // ets:insert/2
    // -----------------------------------------------------------------------

    /// Insert one or more objects into a table.
    ///
    /// `objects` may be a single tuple or a list of tuples.
    ///
    /// OTP source: `erts/emulator/beam/erl_db.c::ets_insert_2`.
    pub fn insert(&self, tid: &Term, caller: &ErlPid, objects: Term) -> Result<(), EtsError> {
        let arc = self.resolve(tid)?;
        let t = arc.read().unwrap();
        t.check_write(caller)?;
        drop(t);

        let objs = if matches!(objects.0, Repr::Tuple(_)) {
            vec![objects]
        } else {
            term_to_list(&objects).ok_or(EtsError::BadArg)?
        };

        let t = arc.read().unwrap();
        for obj in objs {
            t.insert_one(obj)?;
        }
        Ok(())
    }

    // -----------------------------------------------------------------------
    // ets:lookup/2
    // -----------------------------------------------------------------------

    /// Look up all objects with the given key.
    ///
    /// Returns a BEAM list of objects.
    ///
    /// OTP source: `erts/emulator/beam/erl_db.c::ets_lookup_2`.
    pub fn lookup(&self, tid: &Term, caller: &ErlPid, key: Term) -> Result<Term, EtsError> {
        let arc = self.resolve(tid)?;
        let t = arc.read().unwrap();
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
    pub fn lookup_element(
        &self,
        tid: &Term,
        caller: &ErlPid,
        key: Term,
        pos: usize,
    ) -> Result<Term, EtsError> {
        let arc = self.resolve(tid)?;
        let t = arc.read().unwrap();
        t.check_read(caller)?;
        t.lookup_element(&key, pos)
    }

    // -----------------------------------------------------------------------
    // ets:member/2
    // -----------------------------------------------------------------------

    /// Return the atom `true` or `false` for key membership.
    ///
    /// OTP source: `erts/emulator/beam/erl_db.c::ets_member_2`.
    pub fn member(&self, tid: &Term, caller: &ErlPid, key: Term) -> Result<Term, EtsError> {
        let arc = self.resolve(tid)?;
        let t = arc.read().unwrap();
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
    pub fn delete_key(&self, tid: &Term, caller: &ErlPid, key: Term) -> Result<Term, EtsError> {
        let arc = self.resolve(tid)?;
        let t = arc.read().unwrap();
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
    pub fn delete_object(&self, tid: &Term, caller: &ErlPid, obj: Term) -> Result<Term, EtsError> {
        let arc = self.resolve(tid)?;
        let t = arc.read().unwrap();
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
    pub fn first(&self, tid: &Term, caller: &ErlPid) -> Result<Term, EtsError> {
        let arc = self.resolve(tid)?;
        let t = arc.read().unwrap();
        t.check_read(caller)?;
        Ok(t.first().unwrap_or_else(end_of_table))
    }

    /// Return the next key after `key`, or `'$end_of_table'`.
    ///
    /// OTP source: `erl_db.c::ets_next_2`.
    pub fn next(&self, tid: &Term, caller: &ErlPid, key: Term) -> Result<Term, EtsError> {
        let arc = self.resolve(tid)?;
        let t = arc.read().unwrap();
        t.check_read(caller)?;
        Ok(t.next(&key).unwrap_or_else(end_of_table))
    }

    /// Return the last key or `'$end_of_table'`.
    ///
    /// OTP source: `erl_db.c::ets_last_1`.
    pub fn last(&self, tid: &Term, caller: &ErlPid) -> Result<Term, EtsError> {
        let arc = self.resolve(tid)?;
        let t = arc.read().unwrap();
        t.check_read(caller)?;
        Ok(t.last().unwrap_or_else(end_of_table))
    }

    /// Return the previous key before `key`, or `'$end_of_table'`.
    ///
    /// OTP source: `erl_db.c::ets_prev_2`.
    pub fn prev(&self, tid: &Term, caller: &ErlPid, key: Term) -> Result<Term, EtsError> {
        let arc = self.resolve(tid)?;
        let t = arc.read().unwrap();
        t.check_read(caller)?;
        Ok(t.prev(&key).unwrap_or_else(end_of_table))
    }

    // -----------------------------------------------------------------------
    // ets:tab2list/1
    // -----------------------------------------------------------------------

    /// Return all objects as a BEAM list.
    ///
    /// OTP source: `erl_db.c::ets_tab2list_1`.
    pub fn tab2list(&self, tid: &Term, caller: &ErlPid) -> Result<Term, EtsError> {
        let arc = self.resolve(tid)?;
        let t = arc.read().unwrap();
        t.check_read(caller)?;
        let objects = t.tab2list();
        Ok(vec_to_list(objects))
    }

    // -----------------------------------------------------------------------
    // ets:info/1 and ets:info/2
    // -----------------------------------------------------------------------

    /// Return a keyword list of table info.
    ///
    /// OTP source: `erl_db.c::ets_info_1`.
    pub fn info_all(&self, tid: &Term, _caller: &ErlPid) -> Result<Term, EtsError> {
        let arc = self.resolve(tid)?;
        let t = arc.read().unwrap();
        let items = t.info_items();
        let pairs: Vec<Term> = items
            .into_iter()
            .map(|(k, v)| Term(Repr::Tuple(vec![atom_term(k), v])))
            .collect();
        Ok(vec_to_list(pairs))
    }

    /// Return the value for a specific info key, or atom `undefined`.
    ///
    /// OTP source: `erl_db.c::ets_info_2`.
    pub fn info_item(&self, tid: &Term, _caller: &ErlPid, key: &str) -> Result<Term, EtsError> {
        let arc = self.resolve(tid)?;
        let t = arc.read().unwrap();
        Ok(t.info_item(key).unwrap_or_else(|| atom_term("undefined")))
    }

    // -----------------------------------------------------------------------
    // ets:select/2 -- match-spec query
    // -----------------------------------------------------------------------

    /// Run a compiled match spec over the table.
    ///
    /// Compiles the match spec on the fly (no pre-compilation at v0.3; that
    /// lands with `ets:match_spec_compile/1` in v0.4), applies it to each
    /// object, and returns a BEAM list of results.
    ///
    /// OTP source: `erl_db.c::ets_select_2`; per-backend
    /// `db_select_hash` / `db_select_tree`.
    pub fn select(&self, tid: &Term, caller: &ErlPid, spec_term: &Term) -> Result<Term, EtsError> {
        let ms = compile_match_spec(spec_term).map_err(|_| EtsError::BadArg)?;
        let arc = self.resolve(tid)?;
        let t = arc.read().unwrap();
        t.check_read(caller)?;
        let all = t.tab2list();
        let results: Vec<Term> = all.iter().filter_map(|obj| ms.run(obj)).collect();
        Ok(vec_to_list(results))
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
    pub fn match_pattern(
        &self,
        tid: &Term,
        caller: &ErlPid,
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
    pub fn match_object(
        &self,
        tid: &Term,
        caller: &ErlPid,
        pattern: &Term,
    ) -> Result<Term, EtsError> {
        // Build a match spec: [{pattern, [], '$_'}]
        let spec_term = build_dollar_underscore_spec(pattern);
        self.select(tid, caller, &spec_term)
    }

    // -----------------------------------------------------------------------
    // Owner-exit hook construction
    // -----------------------------------------------------------------------

    /// Build an `EtsOwnerExitHook` for the given owner.
    ///
    /// The hook is passed to the process scheduler and called when `owner`
    /// exits.
    pub fn make_owner_exit_hook(&self, owner: ErlPid) -> EtsOwnerExitHook {
        EtsOwnerExitHook { owner }
    }
}

impl Default for EtsRegistry {
    fn default() -> Self {
        Self::new()
    }
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn end_of_table() -> Term {
    atom_term("$end_of_table")
}

fn bool_term(s: &'static str) -> Term {
    atom_term(s)
}

fn atom_name_str(t: &Term) -> Option<String> {
    if let Repr::Atom(a) = &t.0 {
        Some(a.atom().as_str().to_owned())
    } else {
        None
    }
}

/// Build the `{'ETS-TRANSFER', Tid, FromPid, HeirData}` message.
///
/// OTP source: `erl_db.c::send_ets_transfer` -- builds a 4-tuple message
/// and sends it to the heir process.
fn ets_transfer_msg(id: TableId, from: ErlPid, data: Term) -> Term {
    let tag = atom_term("ETS-TRANSFER");
    let tid_term = id.to_term();
    let from_term = pid_term(from);
    Term(Repr::Tuple(vec![tag, tid_term, from_term, data]))
}

/// Build a match spec term `[{Pattern, [], '$$'}]`.
fn build_dollar_dollar_spec(pattern: &Term) -> Term {
    use crate::match_spec::vec_to_list;
    let body = atom_term("$$");
    let clause = Term(Repr::Tuple(vec![pattern.clone(), Term(Repr::Nil), body]));
    vec_to_list(vec![clause])
}

/// Build a match spec term `[{Pattern, [], '$_'}]`.
fn build_dollar_underscore_spec(pattern: &Term) -> Term {
    use crate::match_spec::vec_to_list;
    let body = atom_term("$_");
    let clause = Term(Repr::Tuple(vec![pattern.clone(), Term(Repr::Nil), body]));
    vec_to_list(vec![clause])
}

/// Parse `ets:new/2` option list into `TableOptions`.
///
/// OTP source: `erts/emulator/beam/erl_db.c::ets_new_2` option-parsing loop.
pub fn parse_table_options(opts_term: &Term) -> Result<TableOptions, EtsError> {
    let opts_list = term_to_list(opts_term).ok_or(EtsError::BadArg)?;
    let mut opts = TableOptions::default();

    for opt in opts_list {
        match &opt.0 {
            Repr::Atom(a) => {
                let name = a.atom().as_str().to_owned();
                match name.as_str() {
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
                }
            }
            Repr::Tuple(elems) if elems.len() == 2 => {
                let key_name = if let Repr::Atom(a) = &elems[0].0 {
                    a.atom().as_str().to_owned()
                } else {
                    return Err(EtsError::BadArg);
                };
                match key_name.as_str() {
                    "keypos" => {
                        if let Repr::Int(n) = &elems[1].0 {
                            if *n < 1 {
                                return Err(EtsError::BadKeyPos);
                            }
                            opts.keypos = *n as usize;
                        } else {
                            return Err(EtsError::BadArg);
                        }
                    }
                    "read_concurrency" => {
                        opts.read_concurrency = is_true_atom(&elems[1]);
                    }
                    "write_concurrency" => {
                        opts.write_concurrency = is_true_atom(&elems[1]);
                    }
                    "heir" => {
                        // {heir, none} handled when elems.len() == 2.
                        // {heir, Pid, Data} is len==3 tuple, handled below.
                        if let Repr::Atom(a) = &elems[1].0 {
                            if a.atom().as_str() == "none" {
                                opts.heir = HeirConfig::None;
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
            Repr::Tuple(elems) if elems.len() == 3 => {
                let key_name = if let Repr::Atom(a) = &elems[0].0 {
                    a.atom().as_str().to_owned()
                } else {
                    return Err(EtsError::BadArg);
                };
                if key_name == "heir" {
                    if let Repr::Pid(p) = &elems[1].0 {
                        opts.heir = HeirConfig::Pid {
                            pid: p.inner().clone(),
                            data: elems[2].clone(),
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
    Ok(opts)
}

fn is_true_atom(t: &Term) -> bool {
    if let Repr::Atom(a) = &t.0 {
        a.atom().as_str() == "true"
    } else {
        false
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use dreamvm_term::Repr;

    fn make_pid(id: u32) -> ErlPid {
        let node = "nonode@nohost".parse::<erly_symbols::Atom>().unwrap();
        ErlPid::new(node, id, 0, 0)
    }

    fn atom(s: &str) -> Term {
        let a = erly_symbols::Atom::from_utf8(s.as_bytes()).expect("valid ascii atom");
        Term::atom(a)
    }

    fn int(n: i64) -> Term {
        Term(Repr::Int(n))
    }

    fn tuple(elems: Vec<Term>) -> Term {
        Term(Repr::Tuple(elems))
    }

    fn list_term(v: Vec<Term>) -> Term {
        vec_to_list(v)
    }

    fn default_opts() -> TableOptions {
        TableOptions::default()
    }

    // -----------------------------------------------------------------------
    // Registry creation and lookup
    // -----------------------------------------------------------------------

    #[test]
    fn new_table_assigns_increasing_ids() {
        let mut reg = EtsRegistry::new();
        let owner = make_pid(1);
        let id1 = reg
            .new_table(atom("t1"), default_opts(), owner.clone())
            .unwrap();
        let id2 = reg.new_table(atom("t2"), default_opts(), owner).unwrap();
        assert!(id1.0 < id2.0);
    }

    #[test]
    fn get_by_id_returns_table() {
        let mut reg = EtsRegistry::new();
        let owner = make_pid(1);
        let id = reg.new_table(atom("t"), default_opts(), owner).unwrap();
        assert!(reg.get_by_id(id).is_some());
    }

    #[test]
    fn get_by_id_missing_returns_none() {
        let reg = EtsRegistry::new();
        assert!(reg.get_by_id(TableId(999)).is_none());
    }

    #[test]
    fn named_table_can_be_looked_up_by_name() {
        let mut reg = EtsRegistry::new();
        let owner = make_pid(1);
        let mut opts = default_opts();
        opts.named_table = true;
        reg.new_table(atom("my_table"), opts, owner).unwrap();
        assert!(reg.get_by_name("my_table").is_some());
    }

    #[test]
    fn named_table_conflict_returns_error() {
        let mut reg = EtsRegistry::new();
        let owner = make_pid(1);
        let mut opts = default_opts();
        opts.named_table = true;
        reg.new_table(atom("clash"), opts.clone(), owner.clone())
            .unwrap();
        let result = reg.new_table(atom("clash"), opts, owner);
        assert_eq!(result, Err(EtsError::AlreadyExists));
    }

    // -----------------------------------------------------------------------
    // delete_table
    // -----------------------------------------------------------------------

    #[test]
    fn delete_table_removes_it_from_registry() {
        let mut reg = EtsRegistry::new();
        let owner = make_pid(1);
        let id = reg.new_table(atom("t"), default_opts(), owner).unwrap();
        reg.delete_table(id).unwrap();
        assert!(reg.get_by_id(id).is_none());
    }

    #[test]
    fn delete_nonexistent_table_returns_error() {
        let mut reg = EtsRegistry::new();
        let result = reg.delete_table(TableId(999));
        assert_eq!(result, Err(EtsError::NoSuchTable));
    }

    // -----------------------------------------------------------------------
    // delete/1 (BIF-level, caller-aware)
    // -----------------------------------------------------------------------

    #[test]
    fn delete_by_owner_destroys_table_and_returns_true() {
        // OTP: ets:delete(T) returns true; table is gone after.
        let mut reg = EtsRegistry::new();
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
    fn delete_by_non_owner_returns_access_denied() {
        // OTP: only the owner may destroy the table regardless of protection.
        let mut reg = EtsRegistry::new();
        let owner = make_pid(1);
        let other = make_pid(2);
        let mut opts = default_opts();
        opts.access = AccessMode::Public;
        let id = reg.new_table(atom("t"), opts, owner.clone()).unwrap();
        let tid = id.to_term();
        let result = reg.delete(&tid, &other);
        assert_eq!(result, Err(EtsError::AccessDenied));
        // Table must still exist.
        assert!(reg.get_by_id(id).is_some());
    }

    #[test]
    fn delete_no_such_table_returns_no_such_table() {
        // OTP: ets:delete on a non-existent Tid raises badarg.
        let mut reg = EtsRegistry::new();
        let owner = make_pid(1);
        let bad_tid = Term(Repr::Int(9999));
        let result = reg.delete(&bad_tid, &owner);
        assert_eq!(result, Err(EtsError::NoSuchTable));
    }

    #[test]
    fn delete_removes_named_table_from_name_index() {
        // Named tables must also be removed from the name index.
        let mut reg = EtsRegistry::new();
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
        let mut reg = EtsRegistry::new();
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

    #[test]
    fn member_returns_true_after_insert() {
        let mut reg = EtsRegistry::new();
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
        let mut reg = EtsRegistry::new();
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
        let mut reg = EtsRegistry::new();
        let owner = make_pid(1);
        let id = reg
            .new_table(atom("t"), default_opts(), owner.clone())
            .unwrap();
        let tid = id.to_term();
        reg.insert(&tid, &owner, tuple(vec![int(5), int(10)]))
            .unwrap();
        reg.delete_key(&tid, &owner, int(5)).unwrap();
        let result = reg.lookup(&tid, &owner, int(5)).unwrap();
        assert_eq!(result, Term(Repr::Nil));
    }

    #[test]
    fn delete_object_removes_specific_entry() {
        let mut reg = EtsRegistry::new();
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
        let mut reg = EtsRegistry::new();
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
        let mut reg = EtsRegistry::new();
        let owner = make_pid(1);
        let id = reg
            .new_table(atom("t"), default_opts(), owner.clone())
            .unwrap();
        let tid = id.to_term();
        let first = reg.first(&tid, &owner).unwrap();
        assert_eq!(first, atom("$end_of_table"));
    }

    // -----------------------------------------------------------------------
    // tab2list
    // -----------------------------------------------------------------------

    #[test]
    fn tab2list_returns_all_inserted_objects() {
        let mut reg = EtsRegistry::new();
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
        let mut reg = EtsRegistry::new();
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
        let clause = tuple(vec![head, Term(Repr::Nil), atom("$_")]);
        let spec = list_term(vec![clause]);
        let result = reg.select(&tid, &owner, &spec).unwrap();
        let list = term_to_list(&result).unwrap();
        assert_eq!(list.len(), 2);
    }

    #[test]
    fn select_with_key_guard_filters_correctly() {
        let mut reg = EtsRegistry::new();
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
        let clause = tuple(vec![head, list_term(vec![guard]), atom("$_")]);
        let spec = list_term(vec![clause]);
        let result = reg.select(&tid, &owner, &spec).unwrap();
        let list = term_to_list(&result).unwrap();
        assert_eq!(list.len(), 2); // keys 4 and 5
    }

    // -----------------------------------------------------------------------
    // give_away
    // -----------------------------------------------------------------------

    #[test]
    fn give_away_transfers_ownership() {
        let mut reg = EtsRegistry::new();
        let owner = make_pid(1);
        let new_owner = make_pid(2);
        let id = reg
            .new_table(atom("t"), default_opts(), owner.clone())
            .unwrap();
        let tid = id.to_term();
        let msg = reg
            .give_away(&tid, &owner, new_owner.clone(), atom("gift"))
            .unwrap();
        // Message should be {'ETS-TRANSFER', Tid, FromPid, gift}.
        let Repr::Tuple(elems) = &msg.0 else {
            panic!("expected tuple")
        };
        assert_eq!(elems.len(), 4);
        // Verify ownership changed.
        let arc = reg.get_by_id(id).unwrap();
        let t = arc.read().unwrap();
        assert_eq!(t.owner, new_owner);
    }

    #[test]
    fn give_away_by_non_owner_returns_access_denied() {
        let mut reg = EtsRegistry::new();
        let owner = make_pid(1);
        let other = make_pid(2);
        let id = reg
            .new_table(atom("t"), default_opts(), owner.clone())
            .unwrap();
        let tid = id.to_term();
        let result = reg.give_away(&tid, &other, make_pid(3), atom("data"));
        assert_eq!(result, Err(EtsError::AccessDenied));
    }

    // -----------------------------------------------------------------------
    // handle_owner_exit: destroy on no heir
    // -----------------------------------------------------------------------

    #[test]
    fn handle_owner_exit_destroys_table_when_no_heir() {
        let mut reg = EtsRegistry::new();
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
        let mut reg = EtsRegistry::new();
        let owner = make_pid(1);
        let heir_pid = make_pid(2);
        let mut opts = default_opts();
        opts.heir = HeirConfig::Pid {
            pid: heir_pid.clone(),
            data: atom("my_data"),
        };
        let id = reg.new_table(atom("t"), opts, owner.clone()).unwrap();
        let transfers = reg.handle_owner_exit(&owner);
        assert_eq!(transfers.len(), 1);
        let (new_owner, msg) = &transfers[0];
        assert_eq!(*new_owner, heir_pid);
        // Message: {'ETS-TRANSFER', Tid, FromPid, 'my_data'}
        let Repr::Tuple(elems) = &msg.0 else {
            panic!("expected tuple")
        };
        assert_eq!(elems.len(), 4);
        // Table should still exist, now owned by heir.
        let arc = reg.get_by_id(id).unwrap();
        let t = arc.read().unwrap();
        assert_eq!(t.owner, heir_pid);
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
        let kp = Term(Repr::Tuple(vec![atom("keypos"), int(2)]));
        let opts_term = list_term(vec![kp]);
        let opts = parse_table_options(&opts_term).unwrap();
        assert_eq!(opts.keypos, 2);
    }

    #[test]
    fn parse_table_options_unknown_option_is_bad_arg() {
        let opts_term = list_term(vec![atom("unknown_option_xyz")]);
        let result = parse_table_options(&opts_term);
        assert_eq!(result, Err(EtsError::BadArg));
    }

    #[test]
    fn lookup_element_via_registry() {
        let mut reg = EtsRegistry::new();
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
}
