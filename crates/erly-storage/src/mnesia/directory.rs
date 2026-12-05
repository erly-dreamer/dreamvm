//! Directory walker. Reads a mnesia data directory from disk via
//! [`std::fs`], parses the schema, classifies tables, and surfaces
//! a per-table reader.

use std::borrow::Cow;
use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use crate::dets::DetsObject;
use erly_etf::{BigInt, Sign, Term, term_to_i64};
use erly_symbols::Atom;

use crate::mnesia::cstruct::{Cstruct, Schema, Storage, TableType};
use crate::mnesia::dcd::parse_dcd_for;
use crate::mnesia::dcl::{DclOp, parse_dcl_for};
use crate::mnesia::disc_only::parse_disc_only_for;
use crate::mnesia::error::MnesiaError;
use crate::mnesia::schema::parse_schema;

/// A parsed mnesia data directory.
#[derive(Debug, Clone)]
pub struct MnesiaDirectory {
    root: PathBuf,
    schema: Schema,
    state: DirectoryState,
}

impl MnesiaDirectory {
    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn schema(&self) -> &Schema {
        &self.schema
    }

    pub fn state(&self) -> &DirectoryState {
        &self.state
    }

    /// Read the contents of one table by name. Reads the
    /// underlying file(s) on demand.
    ///
    /// The reader is chosen by the *member format* found in this
    /// directory when one exists: `<tab>.DCD` / `<tab>.DCL` select the
    /// disc-copies reader and `<tab>.DAT` selects the disc-only reader,
    /// because a mnesia data directory holds only the files its owning
    /// node's replica classes produce. This matters in heterogeneous
    /// clusters, where the schema's dominant storage class
    /// ([`Cstruct::storage`]) is a global first-non-empty priority that
    /// can disagree with the local placement (OTP picks the owning
    /// node's class before opening table storage,
    /// `mnesia_loader.erl:52-69,130-163`). When no member file for the
    /// table exists on disk, this offline reader has no owning-node
    /// identity to consult, so it falls back to `cstruct.storage`; a
    /// caller that *does* know the node identity should prefer
    /// [`Cstruct::storage_for_node`] for the node-local classification.
    ///
    /// # Errors
    ///
    /// Returns [`MnesiaError::UnknownTable`] when `name` is not in
    /// the schema. For `disc_copies` and `disc_only_copies` tables,
    /// propagates the file-read and parse errors of the relevant
    /// per-file parser (see [`parse_dcd`], [`parse_dcl`],
    /// [`parse_disc_only`]).
    ///
    /// [`parse_dcd`]: crate::mnesia::parse_dcd
    /// [`parse_dcl`]: crate::mnesia::parse_dcl
    /// [`parse_disc_only`]: crate::mnesia::parse_disc_only
    pub fn read_table(&self, name: &Atom) -> Result<TableView, MnesiaError> {
        let cstruct = self
            .schema
            .get(name)
            .ok_or_else(|| MnesiaError::UnknownTable { name: name.clone() })?;
        // Member-format authority: probe what this directory actually
        // holds before consulting the schema's dominant class. Presence
        // is checked without reading the file so a disc table whose DCD
        // has not been dumped yet still falls through to the schema.
        if self.root.join(format!("{}.DCD", cstruct.name)).exists()
            || self.root.join(format!("{}.DCL", cstruct.name)).exists()
        {
            return self.read_disc_copies(cstruct);
        }
        if self.root.join(format!("{}.DAT", cstruct.name)).exists() {
            return self.read_disc_only(cstruct);
        }
        match &cstruct.storage {
            Storage::RamCopies { .. } => Ok(TableView::RamCopies),
            Storage::DiscCopies { .. } => self.read_disc_copies(cstruct),
            Storage::DiscOnlyCopies { .. } => self.read_disc_only(cstruct),
            Storage::External { backend, nodes } => Ok(TableView::External {
                backend: backend.clone(),
                nodes: nodes.clone(),
            }),
        }
    }

    fn read_disc_copies(&self, cstruct: &Cstruct) -> Result<TableView, MnesiaError> {
        let dcd_path = self.root.join(format!("{}.DCD", cstruct.name));
        let records = match read_optional_file(&dcd_path)? {
            Some(bytes) => parse_dcd_for(&bytes, &cstruct.name)?,
            None => Vec::new(),
        };

        // OTP's dcd2ets/2 (mnesia_log.erl:942-994) loads the DCD into
        // the table first (insert_dcdchunk, :975-976) and only then
        // reads the DCL via load_dcl/2; a DCL that is missing or
        // unreadable contributes zero ops (:992-993) without discarding
        // the already-loaded DCD. Mirror that best-effort behaviour: a
        // DCL read/parse failure surfaces as a typed value in
        // `dcl_recovery` rather than discarding the DCD `records`.
        let dcl_path = self.root.join(format!("{}.DCL", cstruct.name));
        let (ops, dcl_recovery) = match read_optional_file(&dcl_path) {
            Ok(Some(bytes)) => match parse_dcl_for(&bytes, &cstruct.name) {
                // Each op carries the table identity OTP replays by
                // (`add_recs`, `mnesia_log.erl:1002-1024`). This file is
                // `<owner>.DCL` for one specific table, so an op naming
                // another table cannot be attributed by the fold and is
                // withheld as a typed diagnostic instead of being folded
                // into the wrong table.
                Ok(ops) if ops.iter().any(|op| op.tab() != &cstruct.name) => {
                    let foreign: Vec<String> = ops
                        .iter()
                        .filter(|op| op.tab() != &cstruct.name)
                        .map(|op| format!("`{}`", op.tab()))
                        .collect();
                    let err = MnesiaError::DclOpShape {
                        table: cstruct.name.clone(),
                        detail: format!(
                            "op targets {}, not the owning table `{}`",
                            foreign.join(", "),
                            cstruct.name
                        ),
                    };
                    (Vec::new(), Some(Box::new(err)))
                }
                Ok(ops) => (ops, None),
                Err(err) => (Vec::new(), Some(Box::new(err))),
            },
            Ok(None) => (Vec::new(), None),
            Err(err) => (Vec::new(), Some(Box::new(err))),
        };

        Ok(TableView::DiscCopies {
            table_type: cstruct.table_type,
            records,
            ops,
            dcl_recovery,
        })
    }

    fn read_disc_only(&self, cstruct: &Cstruct) -> Result<TableView, MnesiaError> {
        let dat_path = self.root.join(format!("{}.DAT", cstruct.name));
        let objects = match read_optional_file(&dat_path)? {
            Some(bytes) => parse_disc_only_for(&bytes, &cstruct.name)?,
            None => Vec::new(),
        };
        Ok(TableView::DiscOnlyCopies { objects })
    }
}

/// Filesystem-state report.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct DirectoryState {
    pub latest_log_present: bool,
    pub previous_log_present: bool,
    pub fallback_bup_present: bool,
    pub schema_tmp_present: bool,
    pub staging_files: Vec<PathBuf>,
    pub legacy_decision_log_present: bool,
    /// Table-specific `.LOG` files (i.e. `<tab>.LOG` produced by
    /// `mnesia_lib:tab2log/1`). Excludes global logs (`LATEST.LOG`,
    /// `PREVIOUS.LOG`, `DECISION_TAB.LOG`).
    /// OTP lists `.LOG` as a standard real suffix alongside `.DAT`,
    /// `.BUP`, `.DCL`, `.DCD` in `mnesia_schema:real_suffixes/1`
    /// (mnesia_schema.erl:3097).
    pub table_logs: Vec<PathBuf>,
}

/// One table's content, shape-determined by storage type.
///
/// Not `PartialEq`/`Eq`/`Clone`: [`TableView::DiscCopies`] carries an
/// optional typed [`MnesiaError`] (`dcl_recovery`), whose `Io` variant
/// wraps a non-clonable `std::io::Error`. Preserving the typed source
/// chain (per the resilience discipline) takes priority over the
/// derives, which had no caller.
#[derive(Debug)]
pub enum TableView {
    RamCopies,
    DiscCopies {
        /// The table's storage semantics (`set`, `bag`, or
        /// `ordered_set`), from the schema `#cstruct{}`. Drives the
        /// DCL replay fold in [`TableView::current_state`]:
        /// `set`/`ordered_set` replace a same-key record on write,
        /// while `bag` accumulates distinct objects per key.
        table_type: TableType,
        records: Vec<Term>,
        ops: Vec<DclOp>,
        /// Best-effort DCL recovery, mirroring OTP's `dcd2ets/2`
        /// (`mnesia_log.erl:942-994`): the DCD snapshot loads
        /// independently of the DCL redo log, so a DCL that fails to
        /// read does not discard the DCD `records`. When the DCL read,
        /// parse, or owner check failed, the DCD records are still
        /// returned and the DCL error is surfaced here rather than
        /// swallowed; `ops` is then empty. The owner check withholds
        /// ops whose embedded table atom names a different table than
        /// the `<tab>.DCL` being read, since the per-table fold cannot
        /// attribute them (OTP replays by the op's own table identity,
        /// `mnesia_log.erl:1002-1024`). `None` means the DCL read
        /// cleanly (or was absent, which OTP treats as zero ops at
        /// `mnesia_log.erl:992-993`).
        dcl_recovery: Option<Box<MnesiaError>>,
    },
    DiscOnlyCopies {
        objects: Vec<DetsObject>,
    },
    External {
        backend: Atom,
        nodes: Vec<Atom>,
    },
}

impl TableView {
    /// The table's current committed records: the snapshot a tool
    /// inspecting the directory expects first.
    ///
    /// For `disc_copies` this folds the DCL redo-log ops
    /// ([`DiscCopies::ops`](TableView::DiscCopies)) over the DCD
    /// snapshot ([`DiscCopies::records`](TableView::DiscCopies)),
    /// mirroring OTP's `mnesia_log:dcd2ets/2` + `load_dcl/2`
    /// (`mnesia_log.erl:942-994`): the DCD is loaded first, then the
    /// DCL replays write / delete / delete_object / update_counter /
    /// clear_table ops in on-disk order. The raw `records` and `ops`
    /// remain available on the variant for audit-trail callers; this
    /// method is the collapsed current-state view.
    ///
    /// Table-type semantics follow mnesia: `set` and `ordered_set`
    /// replace a same-key record on write; `bag` accumulates distinct
    /// objects per key. The record key is the tuple element at slot 2
    /// (0-based index 1), mnesia's fixed `keypos`.
    ///
    /// *Same key* means different things per table type, because OTP
    /// selects the key-comparison operator by table type
    /// (`stdlib/src/ets.erl:3761-3764`): `ordered_set` identifies keys
    /// with `==`, `set` and `bag` with `=:=`. So in an `ordered_set` the
    /// integer `1` and the float `1.0` are one key -- a write of `1.0`
    /// replaces the record stored under `1`, and a delete of `1` removes
    /// a record stored under `1.0` -- while in a `set` or `bag` they are
    /// two independent keys. For whole objects, `bag` write deduplication
    /// compares records with `=:=`, whereas `delete_object` applies OTP's
    /// `ets:match_delete/2` pattern matching (supporting map subset
    /// patterns, wildcards `'_` / `'$0'` / `'$1'`..., and improper list
    /// tails alongside `=:=` for concrete subterms).
    ///
    /// `disc_only_copies` returns the stored objects directly (a DETS
    /// table has no DCL, so the objects are already the committed
    /// snapshot). `ram_copies` and `external_copies` hold no on-disk
    /// state and return an empty vector.
    ///
    /// Ordering: `set` / `bag` return records in a deterministic
    /// first-seen order (mnesia's hash storage leaves intra-table
    /// order unspecified). `ordered_set` records are sorted by key in
    /// Erlang standard term order, via the canonical
    /// `erly_etf::compare_terms` comparator (oracle-backed against OTP
    /// 29), matching mnesia's ordered-set traversal order.
    ///
    /// # Errors
    ///
    /// For [`TableView::DiscCopies`], returns `Err(err)` when `dcl_recovery`
    /// recorded a `.DCL` read or parse failure, rather than silently returning
    /// an incomplete DCD-only snapshot. Best-effort callers can still inspect
    /// the raw `records` field directly on the variant.
    pub fn current_state(&self) -> Result<Vec<Term>, &MnesiaError> {
        match self {
            TableView::DiscCopies {
                table_type,
                records,
                ops,
                dcl_recovery,
            } => {
                if let Some(err) = dcl_recovery {
                    return Err(err);
                }
                Ok(fold_disc_copies(*table_type, records, ops))
            }
            TableView::DiscOnlyCopies { objects } => Ok(objects
                .iter()
                .map(|object| object.object().clone())
                .collect()),
            TableView::RamCopies | TableView::External { .. } => Ok(Vec::new()),
        }
    }
}

/// Extract a mnesia record's key: the tuple element at slot 2 (0-based
/// index 1), mnesia's fixed `keypos`. Non-tuple or too-short terms
/// (which real mnesia records are never) key on themselves.
fn record_key(record: &Term) -> &Term {
    match record {
        Term::Tuple(fields) if fields.len() >= 2 => &fields[1],
        _ => record,
    }
}

/// Erlang exact term equality (`=:=`), independent of map wire pair order
/// or non-canonical integer tags.
fn exact_eq(left: &Term, right: &Term) -> bool {
    erly_etf::compare_terms_exact(left, right) == Ordering::Equal
}

/// Two keys are the same key, under the equality OTP selects for
/// `table_type`.
///
/// OTP picks the key-comparison operator by table type
/// (`stdlib/src/ets.erl:3761-3764`):
///
/// ```erlang
/// KeyEquality = case ets:info(Table, type) of
///                   ordered_set -> '==';
///                   _ -> '=:='
///               end,
/// ```
///
/// and `ets.erl:690-698` words the same split for `insert/2`: a `set` or
/// `bag` key "matches" (`=:=`) while an `ordered_set` key "compares equal"
/// (`==`). So in an `ordered_set` the integer `1` and the float `1.0` are
/// one key -- writing `1.0` over `1` replaces the row, and deleting `1`
/// removes a row stored under `1.0` -- while in a `set` or `bag` they are
/// two distinct keys. `==` is [`erly_etf::compare_terms`] and `=:=` is
/// [`erly_etf::compare_terms_exact`], so key identity stays representation-
/// independent (for example, map keys with different wire pair order).
fn same_key(table_type: TableType, left: &Term, right: &Term) -> bool {
    match table_type {
        TableType::OrderedSet => erly_etf::compare_terms(left, right) == Ordering::Equal,
        TableType::Set | TableType::Bag => exact_eq(left, right),
    }
}

/// A `set` / `bag` key, ordered (and identified) by Erlang exact equality
/// (`=:=` via [`erly_etf::compare_terms_exact`]) rather than structural
/// `Term` equality.
#[derive(Debug, Clone)]
struct ExactKey(Term);

impl PartialEq for ExactKey {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other) == Ordering::Equal
    }
}

impl Eq for ExactKey {}

impl PartialOrd for ExactKey {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for ExactKey {
    fn cmp(&self, other: &Self) -> Ordering {
        erly_etf::compare_terms_exact(&self.0, &other.0)
    }
}

/// An `ordered_set` key, ordered (and therefore identified) by
/// [`erly_etf::compare_terms`] rather than structurally.
///
/// `compare_terms` is a total order that reports [`Ordering::Equal`]
/// exactly for terms occupying one position in Erlang standard term order,
/// which for numbers means equal *value*. Keying a [`BTreeMap`] on this
/// wrapper therefore collapses `1` and `1.0` into a single entry, matching
/// OTP's `==` key equality without a linear scan.
#[derive(Debug, Clone)]
struct OrderedKey(Term);

impl PartialEq for OrderedKey {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other) == Ordering::Equal
    }
}

impl Eq for OrderedKey {}

impl PartialOrd for OrderedKey {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for OrderedKey {
    fn cmp(&self, other: &Self) -> Ordering {
        erly_etf::compare_terms(&self.0, &other.0)
    }
}

/// Slot index keyed by mnesia's fixed key position, under the key equality
/// its table type selects (see [`same_key`]).
///
/// Both `Matching` (`set`/`bag`, ordered by `=:=`) and `Comparing`
/// (`ordered_set`, ordered by `==`) index into a [`BTreeMap`] backed by the
/// corresponding [`erly_etf`] comparator so key identity and lookup never depend
/// on map pair wire order or non-canonical integer tags.
#[derive(Debug)]
enum KeyIndex {
    /// `set` / `bag`: keys identified with `=:=`.
    Matching(BTreeMap<ExactKey, BTreeSet<usize>>),
    /// `ordered_set`: keys identified with `==`.
    Comparing(BTreeMap<OrderedKey, BTreeSet<usize>>),
}

impl KeyIndex {
    fn new(table_type: TableType) -> Self {
        match table_type {
            TableType::OrderedSet => Self::Comparing(BTreeMap::new()),
            TableType::Set | TableType::Bag => Self::Matching(BTreeMap::new()),
        }
    }

    fn table_type(&self) -> TableType {
        match self {
            // `Bag` and `Set` share the index representation because they
            // share `=:=` key equality; the caller only ever asks this to
            // pick an equality, never to recover the exact table type.
            Self::Matching(_) => TableType::Set,
            Self::Comparing(_) => TableType::OrderedSet,
        }
    }

    fn same_key(&self, left: &Term, right: &Term) -> bool {
        same_key(self.table_type(), left, right)
    }

    fn insert(&mut self, key: &Term, slot: usize) {
        match self {
            Self::Matching(map) => {
                if let Some(indices) = map.get_mut(&ExactKey(key.clone())) {
                    indices.insert(slot);
                } else {
                    map.insert(ExactKey(key.clone()), BTreeSet::from([slot]));
                }
            }
            Self::Comparing(map) => {
                // A present entry keeps its existing representative key
                // term: any key that compares equal names the same class,
                // so the first-seen representative is as good as any.
                if let Some(indices) = map.get_mut(&OrderedKey(key.clone())) {
                    indices.insert(slot);
                } else {
                    map.insert(OrderedKey(key.clone()), BTreeSet::from([slot]));
                }
            }
        }
    }

    fn get(&self, key: &Term) -> Option<&BTreeSet<usize>> {
        match self {
            Self::Matching(map) => map.get(&ExactKey(key.clone())),
            Self::Comparing(map) => map.get(&OrderedKey(key.clone())),
        }
    }

    fn get_mut(&mut self, key: &Term) -> Option<&mut BTreeSet<usize>> {
        match self {
            Self::Matching(map) => map.get_mut(&ExactKey(key.clone())),
            Self::Comparing(map) => map.get_mut(&OrderedKey(key.clone())),
        }
    }

    fn remove(&mut self, key: &Term) -> Option<BTreeSet<usize>> {
        match self {
            Self::Matching(map) => map.remove(&ExactKey(key.clone())),
            Self::Comparing(map) => map.remove(&OrderedKey(key.clone())),
        }
    }

    /// Remove an entry, returning its representative key term alongside its
    /// slots so a caller that puts survivors back does not re-clone a key.
    fn remove_entry(&mut self, key: &Term) -> Option<(Term, BTreeSet<usize>)> {
        match self {
            Self::Matching(map) => map
                .remove_entry(&ExactKey(key.clone()))
                .map(|(owned, indices)| (owned.0, indices)),
            Self::Comparing(map) => map
                .remove_entry(&OrderedKey(key.clone()))
                .map(|(owned, indices)| (owned.0, indices)),
        }
    }

    /// Re-insert an entry under a key term the caller already owns.
    fn reinsert(&mut self, key: Term, slots: BTreeSet<usize>) {
        match self {
            Self::Matching(map) => {
                map.insert(ExactKey(key), slots);
            }
            Self::Comparing(map) => {
                map.insert(OrderedKey(key), slots);
            }
        }
    }

    fn clear(&mut self) {
        match self {
            Self::Matching(map) => map.clear(),
            Self::Comparing(map) => map.clear(),
        }
    }

    #[cfg(test)]
    fn entries(&self) -> Box<dyn Iterator<Item = (&Term, &BTreeSet<usize>)> + '_> {
        match self {
            Self::Matching(map) => Box::new(map.iter().map(|(key, slots)| (&key.0, slots))),
            Self::Comparing(map) => Box::new(map.iter().map(|(key, slots)| (&key.0, slots))),
        }
    }
}

/// Replay storage preserving first-seen record slots while indexing mnesia's
/// fixed key position.
///
/// Tombstones let delete followed by write append at the end, while set writes
/// can replace their first same-key record in place. The index owns one copy
/// of each distinct key rather than cloning a key for every comparison, and
/// identifies keys under the equality the table type selects (see
/// [`same_key`]).
struct ReplayTable {
    slots: Vec<Option<Term>>,
    by_key: KeyIndex,
}

impl ReplayTable {
    fn from_records(table_type: TableType, records: &[Term]) -> Self {
        let mut table = Self {
            slots: Vec::with_capacity(records.len()),
            by_key: KeyIndex::new(table_type),
        };
        for record in records {
            table.append(record.clone());
        }
        table
    }

    fn insert_index(&mut self, key: &Term, slot: usize) {
        self.by_key.insert(key, slot);
    }

    fn append(&mut self, record: Term) {
        let slot = self.slots.len();
        self.insert_index(record_key(&record), slot);
        self.slots.push(Some(record));
    }

    fn first_with_key(&self, key: &Term) -> Option<usize> {
        self.by_key
            .get(key)
            .and_then(|indices| indices.first().copied())
    }

    fn replace(&mut self, slot: usize, record: Term) {
        let old_key = record_key(
            self.slots[slot]
                .as_ref()
                .expect("replay index only contains live slots"),
        );
        let new_key = record_key(&record);
        // Keys that are the *same key* under this table's equality keep
        // their index entry even when the terms differ structurally: an
        // `ordered_set` write of `1.0` over `1` replaces the record (key
        // included) but leaves the equivalence class -- and so the entry --
        // untouched.
        if !self.by_key.same_key(old_key, new_key) {
            let old_key_is_empty = {
                let indices = self
                    .by_key
                    .get_mut(old_key)
                    .expect("live slot has a key index");
                indices.remove(&slot);
                indices.is_empty()
            };
            if old_key_is_empty {
                self.by_key.remove(old_key);
            }
            self.insert_index(new_key, slot);
        }
        self.slots[slot] = Some(record);
    }

    fn remove_key(&mut self, key: &Term) {
        let Some(indices) = self.by_key.remove(key) else {
            return;
        };
        for slot in indices {
            self.slots[slot] = None;
        }
    }

    /// Returns `true` if a live slot holds an object `=:=` to `object`.
    fn contains_exact_object(&self, object: &Term) -> bool {
        let Some(indices) = self.by_key.get(record_key(object)) else {
            return false;
        };
        indices.iter().any(|&slot| {
            self.slots[slot]
                .as_ref()
                .is_some_and(|rec| exact_eq(rec, object))
        })
    }

    /// Remove every record matched by `pattern` under OTP's `ets:match_delete`
    /// semantics (`mnesia_log.erl:1008-1010`).
    ///
    /// When the key slot is concrete (contains no map and no match variable),
    /// candidate lookup restricts to the matching key bucket in `by_key`;
    /// when the key slot itself contains a map or match variable, scans live
    /// slots and removes matching entries from `by_key`.
    fn delete_object_matching(&mut self, pattern: &Term) {
        let key = record_key(pattern);
        if matches!(pattern, Term::Tuple(fields) if fields.len() >= 2) && !key_needs_scan(key) {
            let Some((owned_key, indices)) = self.by_key.remove_entry(key) else {
                return;
            };
            let mut survivors = BTreeSet::new();
            for slot in indices {
                if self.slots[slot]
                    .as_ref()
                    .is_some_and(|rec| match_delete_matches(pattern, rec))
                {
                    self.slots[slot] = None;
                } else {
                    survivors.insert(slot);
                }
            }
            if !survivors.is_empty() {
                self.by_key.reinsert(owned_key, survivors);
            }
            return;
        }

        for slot in 0..self.slots.len() {
            let matched = self.slots[slot]
                .as_ref()
                .is_some_and(|rec| match_delete_matches(pattern, rec));
            if matched {
                let removed = self.slots[slot].take().expect("slot was live");
                let removed_key = record_key(&removed);
                let empty = {
                    let indices = self
                        .by_key
                        .get_mut(removed_key)
                        .expect("live slot has a key index");
                    indices.remove(&slot);
                    indices.is_empty()
                };
                if empty {
                    self.by_key.remove(removed_key);
                }
            }
        }
    }

    #[cfg(test)]
    fn assert_consistent(&self) {
        for (key, indices) in self.by_key.entries() {
            assert!(!indices.is_empty(), "index must not retain empty keys");
            for slot in indices {
                let record = self.slots[*slot]
                    .as_ref()
                    .expect("every indexed slot must be live");
                // The entry's key term is a representative of its
                // equivalence class, not necessarily `=:=` to the record's
                // own key: an `ordered_set` entry first seen as `1` still
                // holds the record whose key is `1.0`.
                assert!(
                    self.by_key.same_key(record_key(record), key),
                    "indexed slot must live under a key equal to its embedded record key"
                );
            }
        }
        for (slot, record) in self.slots.iter().enumerate() {
            let Some(record) = record else {
                continue;
            };
            assert!(
                self.by_key
                    .get(record_key(record))
                    .is_some_and(|indices| indices.contains(&slot)),
                "every live slot must appear in the key index"
            );
        }
    }

    fn clear(&mut self) {
        self.slots.clear();
        self.by_key.clear();
    }

    fn into_records(self) -> Vec<Term> {
        self.slots.into_iter().flatten().collect()
    }
}

/// Fold the DCL op stream over the DCD snapshot, reproducing a
/// `disc_copies` table's committed records. See
/// [`TableView::current_state`] for the OTP precedent and semantics.
fn fold_disc_copies(table_type: TableType, records: &[Term], ops: &[DclOp]) -> Vec<Term> {
    let mut working = ReplayTable::from_records(table_type, records);
    for op in ops {
        match op {
            DclOp::Write { key, value, .. } => match table_type {
                TableType::Set | TableType::OrderedSet => {
                    // Replace a same-key record in place (preserving its
                    // position); append when the key is new. A
                    // well-formed set/ordered_set holds at most one
                    // record per key. "Same key" is the table type's own
                    // equality (see `same_key`), so an `ordered_set` write
                    // of `1.0` replaces the row stored under `1`.
                    match working.first_with_key(key) {
                        Some(slot) => working.replace(slot, value.clone()),
                        None => working.append(value.clone()),
                    }
                }
                TableType::Bag => {
                    // OTP's ets:insert on a bag ignores an identical (=:=)
                    // existing object, preserving first-seen slot order.
                    if !working.contains_exact_object(value) {
                        working.append(value.clone());
                    }
                }
            },
            DclOp::Delete { key, .. } => {
                working.remove_key(key);
            }
            DclOp::DeleteObject { value, .. } => {
                // mnesia `delete_object` replays via `ets:match_delete/2`.
                working.delete_object_matching(value);
            }
            DclOp::ClearTable { .. } => {
                working.clear();
            }
            DclOp::UpdateCounter {
                key,
                record_name,
                increment,
                ..
            } => apply_update_counter(&mut working, key, record_name, *increment),
        }
        #[cfg(test)]
        working.assert_consistent();
    }
    let mut working = working.into_records();
    // `ordered_set` traverses records in Erlang standard term order of
    // the key (keypos 2, 0-based index 1), via the canonical
    // `erly_etf::compare_terms`. `set` / `bag` carry no order guarantee
    // and keep the first-seen fold order. A well-formed ordered_set
    // holds one record per key, so the key sort needs no tie-break.
    if matches!(table_type, TableType::OrderedSet) {
        working.sort_by(|a, b| erly_etf::compare_terms(record_key(a), record_key(b)));
    }
    working
}

/// Apply an `update_counter` op, mirroring OTP's
/// `mnesia_log.erl:1011-1024` / `mnesia_tm:do_update_op/3`: a mnesia
/// counter record is `{RecName, Key, Integer}` with the counter at
/// element 3. When the existing record updates to a non-negative `i64`,
/// field 3 is updated in place; when the key is absent, the existing record
/// is not counter-shaped, or the updated value would be negative, mnesia
/// replaces the record with `{RecName, Key, max(Incr, 0)}`.
fn apply_update_counter(working: &mut ReplayTable, key: &Term, record_name: &Atom, increment: i64) {
    let existing =
        working
            .first_with_key(key)
            .and_then(|slot| match working.slots[slot].as_ref() {
                Some(Term::Tuple(fields)) if fields.len() >= 3 => {
                    term_to_i64(&fields[2]).map(|current| (slot, current))
                }
                _ => None,
            });
    match existing {
        Some((slot, cur)) => {
            let next = cur.saturating_add(increment);
            if next >= 0 {
                if let Some(Term::Tuple(fields)) = &mut working.slots[slot] {
                    fields[2] = i64_to_term(next);
                }
            } else {
                let fallback = Term::Tuple(vec![
                    Term::Atom(record_name.clone()),
                    key.clone(),
                    i64_to_term(increment.max(0)),
                ]);
                working.replace(slot, fallback);
            }
        }
        None => {
            // Absent key (or non-counter record at the key): OTP's
            // ets:update_counter throws and mnesia inserts `{RecName, Key, max(Incr, 0)}`.
            working.remove_key(key);
            let initial = increment.max(0);
            working.append(Term::Tuple(vec![
                Term::Atom(record_name.clone()),
                key.clone(),
                i64_to_term(initial),
            ]));
        }
    }
}

fn is_dollar_var(name: &str) -> bool {
    let Some(digits) = name.strip_prefix('$') else {
        return false;
    };
    match digits.as_bytes() {
        [] => false,
        [b'0'] => true,
        [b'1'..=b'9', rest @ ..] => rest.iter().all(|b| b.is_ascii_digit()),
        _ => false,
    }
}

fn key_needs_scan(term: &Term) -> bool {
    let mut stack = vec![term];
    while let Some(cur) = stack.pop() {
        match cur {
            Term::Map(_) => return true,
            Term::Atom(a) if a.as_str() == "_" || is_dollar_var(a.as_str()) => return true,
            Term::Tuple(fields) => stack.extend(fields.iter()),
            Term::List { elements, tail } => {
                stack.extend(elements.iter());
                stack.push(tail);
            }
            _ => {}
        }
    }
    false
}

fn match_delete_matches<'a>(pattern: &'a Term, target: &'a Term) -> bool {
    let mut stack: Vec<(&'a Term, Cow<'a, Term>)> = vec![(pattern, Cow::Borrowed(target))];
    let mut bindings: Vec<(&'a str, Cow<'a, Term>)> = Vec::new();
    while let Some((pat, tgt)) = stack.pop() {
        match pat {
            Term::Atom(a) if a.as_str() == "_" => {}
            Term::Atom(a) if is_dollar_var(a.as_str()) => {
                let name = a.as_str();
                if let Some((_, bound)) = bindings.iter().find(|(n, _)| *n == name) {
                    if !exact_eq(bound.as_ref(), tgt.as_ref()) {
                        return false;
                    }
                } else {
                    bindings.push((name, tgt));
                }
            }
            Term::Tuple(p_fields) => {
                let Cow::Borrowed(Term::Tuple(t_fields)) = tgt else {
                    return false;
                };
                if p_fields.len() != t_fields.len() {
                    return false;
                }
                for (p, t) in p_fields.iter().zip(t_fields.iter()).rev() {
                    stack.push((p, Cow::Borrowed(t)));
                }
            }
            Term::List { .. } => {
                let Cow::Borrowed(mut t_cur) = tgt else {
                    return false;
                };
                if !matches!(t_cur, Term::List { .. }) {
                    return false;
                }
                let mut p_elems: Vec<&Term> = Vec::new();
                let mut p_cur = pat;
                while let Term::List { elements, tail } = p_cur {
                    p_elems.extend(elements.iter());
                    p_cur = tail;
                }
                let mut t_elems: Vec<&Term> = Vec::new();
                while let Term::List { elements, tail } = t_cur {
                    t_elems.extend(elements.iter());
                    t_cur = tail;
                }
                if t_elems.len() < p_elems.len() {
                    return false;
                }
                if t_elems.len() == p_elems.len() {
                    stack.push((p_cur, Cow::Borrowed(t_cur)));
                } else {
                    match p_cur {
                        Term::Atom(a) if a.as_str() == "_" => {}
                        Term::Atom(a) if is_dollar_var(a.as_str()) => {
                            let rest_tail = Term::List {
                                elements: t_elems[p_elems.len()..]
                                    .iter()
                                    .copied()
                                    .cloned()
                                    .collect(),
                                tail: Box::new(t_cur.clone()),
                            };
                            stack.push((p_cur, Cow::Owned(rest_tail)));
                        }
                        _ => return false,
                    }
                }
                for (p, &t) in p_elems.into_iter().zip(&t_elems).rev() {
                    stack.push((p, Cow::Borrowed(t)));
                }
            }
            Term::Map(p_pairs) => {
                let Cow::Borrowed(Term::Map(t_pairs)) = tgt else {
                    return false;
                };
                for (pk, pv) in p_pairs.iter().rev() {
                    let Some((_, tv)) = t_pairs.iter().find(|(tk, _)| exact_eq(pk, tk)) else {
                        return false;
                    };
                    stack.push((pv, Cow::Borrowed(tv)));
                }
            }
            _ => {
                if !exact_eq(pat, tgt.as_ref()) {
                    return false;
                }
            }
        }
    }
    true
}

/// Encode an `i64` counter value as the narrowest integer term OTP's
/// `term_to_binary/1` would use: `SMALL_INTEGER_EXT` for `0..=255`,
/// `INTEGER_EXT` for the `i32` range, else a little-endian base-256
/// bignum. No silent truncation.
fn i64_to_term(n: i64) -> Term {
    if let Ok(v) = u8::try_from(n) {
        Term::SmallInteger(v)
    } else if let Ok(v) = i32::try_from(n) {
        Term::Integer(v)
    } else {
        let sign = if n < 0 {
            Sign::Negative
        } else {
            Sign::Positive
        };
        let mut mag = i128::from(n).unsigned_abs();
        let mut digits = Vec::with_capacity(std::mem::size_of::<i64>());
        while mag > 0 {
            digits.push((mag & 0xff) as u8);
            mag >>= 8;
        }
        Term::BigInt(BigInt { sign, digits })
    }
}

/// Open a mnesia data directory and parse its schema.
///
/// # Errors
///
/// Returns [`MnesiaError::SchemaMissing`] when the directory has no
/// `schema.DAT`, [`MnesiaError::Io`] for filesystem failures while
/// reading the schema or listing the directory, and
/// [`MnesiaError::Schema`] / [`MnesiaError::SchemaRowShape`] (and
/// related cstruct errors) when the schema bytes fail to parse.
pub fn open(path: impl AsRef<Path>) -> Result<MnesiaDirectory, MnesiaError> {
    let raw_path = path.as_ref();
    let root = std::path::absolute(raw_path).map_err(|source| MnesiaError::Io {
        path: raw_path.to_path_buf(),
        source,
    })?;
    let schema_path = root.join("schema.DAT");
    let Some(schema_bytes) = read_optional_file(&schema_path)? else {
        return Err(MnesiaError::SchemaMissing { root });
    };
    let schema = parse_schema(&schema_bytes)?;
    let state = scan_state(&root)?;

    Ok(MnesiaDirectory {
        root,
        schema,
        state,
    })
}

fn scan_state(root: &Path) -> Result<DirectoryState, MnesiaError> {
    let entries = fs::read_dir(root).map_err(|source| MnesiaError::Io {
        path: root.to_path_buf(),
        source,
    })?;

    let mut state = DirectoryState::default();
    for entry in entries {
        let entry = entry.map_err(|source| MnesiaError::Io {
            path: root.to_path_buf(),
            source,
        })?;
        let path = entry.path();
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        match name {
            "LATEST.LOG" => state.latest_log_present = true,
            "PREVIOUS.LOG" => state.previous_log_present = true,
            "FALLBACK.BUP" => state.fallback_bup_present = true,
            "schema.DAT.tmp" => state.schema_tmp_present = true,
            "DECISION.LOG" | "PDECISION.LOG" => {
                state.legacy_decision_log_present = true;
            }
            // Global decision table log (`mnesia_log:decision_tab_name/0`),
            // not a table-local `<tab>.LOG`.
            "DECISION_TAB.LOG" => {}
            _ => {
                if has_staging_suffix(name) {
                    state.staging_files.push(path);
                } else if name.ends_with(".LOG") {
                    // Catch-all for table-level .LOG files (e.g.
                    // `<tab>.LOG` from mnesia_lib:tab2log/1). OTP
                    // lists .LOG as a standard real suffix in
                    // mnesia_schema:real_suffixes/1 (mnesia_schema.erl:3097).
                    state.table_logs.push(path);
                }
            }
        }
    }

    Ok(state)
}

fn has_staging_suffix(name: &str) -> bool {
    // OTP's mnesia_schema:tmp_suffixes/1 (mnesia_schema.erl:3101):
    // [".TMP", ".BUPTMP", ".RET", ".DMP", "."].
    // ".LOGTMP" is NOT in OTP's taxonomy; tab2logtmp/1 in mnesia_lib
    // produces such files as intermediate log artefacts, but they are
    // not classified as staging/temporary by OTP's suffix taxonomy.
    // The trailing "." (bare-dot files) is deferred -- it is in OTP's
    // list but its meaning in a forensic scan is ambiguous (open question
    // for `erly-storage` mnesia directory).
    let suffixes = [".TMP", ".BUPTMP", ".RET", ".DMP"];
    suffixes.iter().any(|suffix| name.ends_with(suffix))
}

fn read_optional_file(path: &Path) -> Result<Option<Vec<u8>>, MnesiaError> {
    match fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(source) => Err(MnesiaError::Io {
            path: path.to_path_buf(),
            source,
        }),
    }
}

#[cfg(test)]
mod tests {
    use erly_etf::EtfFloat;
    use proptest::prelude::*;

    use super::*;

    fn atom(name: &str) -> Atom {
        name.parse().expect("valid test atom")
    }

    fn int(n: u8) -> Term {
        Term::SmallInteger(n)
    }

    /// Half the raw key range maps to integers and half to floats of the
    /// same value, so `key(k)` and `key(k + KEY_SPAN)` are numerically
    /// equal but not `=:=`. That pair is exactly what distinguishes
    /// `ordered_set` key equality (`==`) from `set` / `bag` (`=:=`), and
    /// without it the generator could never reach the split.
    const KEY_SPAN: u8 = 12;

    fn key(raw: u8) -> Term {
        let n = raw % (KEY_SPAN * 2);
        if n < KEY_SPAN {
            Term::SmallInteger(n)
        } else {
            Term::Float(EtfFloat::try_from(f64::from(n - KEY_SPAN)).expect("finite test float"))
        }
    }

    fn record(raw_key: u8, value: u8) -> Term {
        Term::Tuple(vec![Term::Atom(atom("t")), key(raw_key), int(value)])
    }

    fn table_type(raw: u8) -> TableType {
        match raw % 3 {
            0 => TableType::Set,
            1 => TableType::OrderedSet,
            _ => TableType::Bag,
        }
    }

    fn op(raw: (u8, u8, u8, i8)) -> DclOp {
        let (kind, raw_key, value_key, payload) = raw;
        let tab = atom("t");
        let key_term = key(raw_key);
        match kind % 5 {
            0 => DclOp::Write {
                tab,
                key: key_term,
                // Keep the DCL key independent from the record's key. Real
                // logs agree, but the public typed op permits disagreement
                // and the indexed fold must retain the simple fold's behavior.
                value: record(value_key, payload.cast_unsigned()),
            },
            1 => DclOp::Delete {
                tab,
                key: key_term,
                value: Term::Nil,
            },
            2 => DclOp::DeleteObject {
                tab,
                key: key_term,
                value: record(value_key, payload.cast_unsigned()),
            },
            3 => DclOp::UpdateCounter {
                tab,
                key: key_term,
                record_name: atom("t"),
                increment: i64::from(payload),
            },
            _ => DclOp::ClearTable { tab },
        }
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(512))]

        #[test]
        fn indexed_replay_matches_simple_ordered_fold(
            raw_table_type in any::<u8>(),
            raw_records in prop::collection::vec(
                (any::<bool>(), 0u8..(KEY_SPAN * 2), any::<u8>()),
                0..40,
            ),
            raw_ops in prop::collection::vec(
                (0u8..5, 0u8..(KEY_SPAN * 2), 0u8..(KEY_SPAN * 2), any::<i8>()),
                0..80,
            ),
        ) {
            let table_type = table_type(raw_table_type);
            let records: Vec<Term> = raw_records
                .into_iter()
                .map(|(malformed, raw_key, value)| {
                    if malformed {
                        key(raw_key)
                    } else {
                        record(raw_key, value)
                    }
                })
                .collect();
            let ops: Vec<DclOp> = raw_ops.into_iter().map(op).collect();

            prop_assert_eq!(
                fold_disc_copies(table_type, &records, &ops),
                fold_disc_copies_reference(table_type, &records, &ops),
            );
        }
    }

    /// The former whole-table-scan fold, retained as an
    /// indexing-consistency witness for the indexed implementation.
    /// It shares the key comparison and counter conversion with the
    /// indexed fold, so the property above is a regression net for
    /// the index, not an independent oracle for replay semantics;
    /// the unit tests below pin those semantics against explicit
    /// expectations.
    fn fold_disc_copies_reference(
        table_type: TableType,
        records: &[Term],
        ops: &[DclOp],
    ) -> Vec<Term> {
        let mut working = records.to_vec();
        for op in ops {
            match op {
                DclOp::Write { key, value, .. } => match table_type {
                    TableType::Set | TableType::OrderedSet => {
                        match working
                            .iter()
                            .position(|record| same_key(table_type, record_key(record), key))
                        {
                            Some(index) => working[index] = value.clone(),
                            None => working.push(value.clone()),
                        }
                    }
                    TableType::Bag => {
                        // Whole-object `=:=`, preserving first-seen order.
                        if !working.iter().any(|record| exact_eq(record, value)) {
                            working.push(value.clone());
                        }
                    }
                },
                DclOp::Delete { key, .. } => {
                    working.retain(|record| !same_key(table_type, record_key(record), key));
                }
                DclOp::DeleteObject { value, .. } => {
                    working.retain(|record| !match_delete_matches(value, record));
                }
                DclOp::ClearTable { .. } => working.clear(),
                DclOp::UpdateCounter {
                    key,
                    record_name,
                    increment,
                    ..
                } => {
                    apply_update_counter_reference(
                        table_type,
                        &mut working,
                        key,
                        record_name,
                        *increment,
                    );
                }
            }
        }
        if matches!(table_type, TableType::OrderedSet) {
            working.sort_by(|left, right| {
                erly_etf::compare_terms(record_key(left), record_key(right))
            });
        }
        working
    }

    fn apply_update_counter_reference(
        table_type: TableType,
        working: &mut Vec<Term>,
        key: &Term,
        record_name: &Atom,
        increment: i64,
    ) {
        let existing = working
            .iter()
            .position(|record| same_key(table_type, record_key(record), key))
            .and_then(|index| match &working[index] {
                Term::Tuple(fields) if fields.len() >= 3 => {
                    term_to_i64(&fields[2]).map(|current| (index, current))
                }
                _ => None,
            });
        match existing {
            Some((index, current)) => {
                let next = current.saturating_add(increment);
                if next >= 0 {
                    if let Term::Tuple(fields) = &mut working[index] {
                        fields[2] = i64_to_term(next);
                    }
                } else {
                    working[index] = Term::Tuple(vec![
                        Term::Atom(record_name.clone()),
                        key.clone(),
                        i64_to_term(increment.max(0)),
                    ]);
                }
            }
            None => {
                working.retain(|record| !same_key(table_type, record_key(record), key));
                working.push(Term::Tuple(vec![
                    Term::Atom(record_name.clone()),
                    key.clone(),
                    i64_to_term(increment.max(0)),
                ]));
            }
        }
    }

    #[test]
    fn replay_uses_order_independent_map_equality_for_set_keys_and_bag_dedup() {
        let map_ab = Term::Map(vec![
            (Term::Atom(atom("a")), int(1)),
            (Term::Atom(atom("b")), int(2)),
        ]);
        let map_ba = Term::Map(vec![
            (Term::Atom(atom("b")), int(2)),
            (Term::Atom(atom("a")), int(1)),
        ]);
        let rec_ab = Term::Tuple(vec![Term::Atom(atom("t")), map_ab.clone(), int(10)]);
        let rec_ba = Term::Tuple(vec![Term::Atom(atom("t")), map_ba.clone(), int(20)]);

        let set_res = fold_disc_copies(
            TableType::Set,
            std::slice::from_ref(&rec_ab),
            &[DclOp::Write {
                tab: atom("t"),
                key: map_ba.clone(),
                value: rec_ba.clone(),
            }],
        );
        assert_eq!(set_res, vec![rec_ba]);

        let bag_obj_ab = Term::Tuple(vec![Term::Atom(atom("t")), int(1), map_ab]);
        let bag_obj_ba = Term::Tuple(vec![Term::Atom(atom("t")), int(1), map_ba]);
        let bag_res = fold_disc_copies(
            TableType::Bag,
            std::slice::from_ref(&bag_obj_ab),
            &[DclOp::Write {
                tab: atom("t"),
                key: int(1),
                value: bag_obj_ba,
            }],
        );
        assert_eq!(bag_res, vec![bag_obj_ab]);
    }

    #[test]
    fn replay_delete_object_matches_map_patterns_like_otp() {
        let rec1 = Term::Tuple(vec![
            Term::Atom(atom("t")),
            int(1),
            Term::Map(vec![
                (Term::Atom(atom("a")), int(1)),
                (Term::Atom(atom("b")), int(2)),
            ]),
        ]);
        let rec2 = Term::Tuple(vec![
            Term::Atom(atom("t")),
            int(2),
            Term::Map(vec![(Term::Atom(atom("a")), int(9))]),
        ]);
        let pat = Term::Tuple(vec![
            Term::Atom(atom("t")),
            int(1),
            Term::Map(vec![(Term::Atom(atom("a")), int(1))]),
        ]);
        let res = fold_disc_copies(
            TableType::Bag,
            &[rec1, rec2.clone()],
            &[DclOp::DeleteObject {
                tab: atom("t"),
                key: int(1),
                value: pat,
            }],
        );
        assert_eq!(res, vec![rec2]);

        // Also when the key position itself contains a map pattern.
        let map_key_rec = Term::Tuple(vec![
            Term::Atom(atom("t")),
            Term::Map(vec![
                (Term::Atom(atom("a")), int(1)),
                (Term::Atom(atom("b")), int(2)),
            ]),
            int(10),
        ]);
        let map_key_pat = Term::Tuple(vec![
            Term::Atom(atom("t")),
            Term::Map(vec![(Term::Atom(atom("a")), int(1))]),
            int(10),
        ]);
        let res_map_key = fold_disc_copies(
            TableType::Set,
            &[map_key_rec],
            &[DclOp::DeleteObject {
                tab: atom("t"),
                key: Term::Map(vec![(Term::Atom(atom("a")), int(1))]),
                value: map_key_pat,
            }],
        );
        assert!(res_map_key.is_empty());
    }

    #[test]
    fn replay_delete_object_supports_improper_list_tails_and_literal_leading_zero_dollar_atoms() {
        let list_123 = Term::List {
            elements: vec![int(1), int(2), int(3)],
            tail: Box::new(Term::Nil),
        };
        let list_23 = Term::List {
            elements: vec![int(2), int(3)],
            tail: Box::new(Term::Nil),
        };

        // `[1 | '_']` matches `[1, 2, 3]` directly and inside a map value.
        let rec_in_map = Term::Tuple(vec![
            Term::Atom(atom("t")),
            int(1),
            Term::Map(vec![
                (Term::Atom(atom("items")), list_123.clone()),
                (Term::Atom(atom("extra")), int(7)),
            ]),
        ]);
        let pat_wildcard_tail_in_map = Term::Tuple(vec![
            Term::Atom(atom("t")),
            int(1),
            Term::Map(vec![(
                Term::Atom(atom("items")),
                Term::List {
                    elements: vec![int(1)],
                    tail: Box::new(Term::Atom(atom("_"))),
                },
            )]),
        ]);
        let res = fold_disc_copies(
            TableType::Bag,
            std::slice::from_ref(&rec_in_map),
            &[DclOp::DeleteObject {
                tab: atom("t"),
                key: int(1),
                value: pat_wildcard_tail_in_map,
            }],
        );
        assert!(res.is_empty(), "[1 | '_'] inside map value must match");

        // `[1 | '$1']` binds `$1` to `[2, 3]`, rejecting `{1, [1, 2, 3]}` and matching `{[2, 3], [1, 2, 3]}`.
        let rec_mismatch = Term::Tuple(vec![
            Term::Atom(atom("t")),
            int(1),
            Term::Tuple(vec![int(1), list_123.clone()]),
        ]);
        let rec_match = Term::Tuple(vec![
            Term::Atom(atom("t")),
            int(2),
            Term::Tuple(vec![list_23, list_123]),
        ]);
        let pat_var_tail = |k| {
            Term::Tuple(vec![
                Term::Atom(atom("t")),
                int(k),
                Term::Tuple(vec![
                    Term::Atom(atom("$1")),
                    Term::List {
                        elements: vec![int(1)],
                        tail: Box::new(Term::Atom(atom("$1"))),
                    },
                ]),
            ])
        };
        let res_var_tail = fold_disc_copies(
            TableType::Bag,
            &[rec_mismatch.clone(), rec_match],
            &[
                DclOp::DeleteObject {
                    tab: atom("t"),
                    key: int(1),
                    value: pat_var_tail(1),
                },
                DclOp::DeleteObject {
                    tab: atom("t"),
                    key: int(2),
                    value: pat_var_tail(2),
                },
            ],
        );
        assert_eq!(res_var_tail, vec![rec_mismatch]);

        // Leading-zero dollar atoms (`'$00'`, `'$01'`) match literally, unlike `'$0'`.
        let lit_target = Term::Tuple(vec![Term::Atom(atom("t")), int(1), Term::Atom(atom("x"))]);
        let lit_00 = Term::Tuple(vec![Term::Atom(atom("t")), int(1), Term::Atom(atom("$00"))]);
        let lit_01 = Term::Tuple(vec![Term::Atom(atom("t")), int(1), Term::Atom(atom("$01"))]);
        let res_leading_zero = fold_disc_copies(
            TableType::Bag,
            std::slice::from_ref(&lit_target),
            &[
                DclOp::DeleteObject {
                    tab: atom("t"),
                    key: int(1),
                    value: lit_00.clone(),
                },
                DclOp::DeleteObject {
                    tab: atom("t"),
                    key: int(1),
                    value: lit_01.clone(),
                },
            ],
        );
        assert_eq!(
            res_leading_zero,
            vec![lit_target],
            "'$00' and '$01' must not act as match variables"
        );
        // Literal `'$00'` matches a stored literal `'$00'`.
        let res_exact_00 = fold_disc_copies(
            TableType::Bag,
            std::slice::from_ref(&lit_00),
            &[DclOp::DeleteObject {
                tab: atom("t"),
                key: int(1),
                value: lit_00.clone(),
            }],
        );
        assert!(res_exact_00.is_empty());
    }

    #[test]
    fn replay_duplicate_bag_write_preserves_first_seen_order() {
        let rec_a = record(1, 10);
        let rec_b = record(2, 20);
        let res = fold_disc_copies(
            TableType::Bag,
            &[rec_a.clone(), rec_b.clone()],
            &[DclOp::Write {
                tab: atom("t"),
                key: key(1),
                value: rec_a.clone(),
            }],
        );
        assert_eq!(res, vec![rec_a, rec_b]);
    }

    #[test]
    fn replay_counter_reads_eight_byte_bigint_values() {
        let start = (1_i64 << 56) + 5;
        let rec = Term::Tuple(vec![Term::Atom(atom("c")), int(1), i64_to_term(start)]);
        let res = fold_disc_copies(
            TableType::Set,
            &[rec],
            &[DclOp::UpdateCounter {
                tab: atom("c"),
                key: int(1),
                record_name: atom("c"),
                increment: 10,
            }],
        );
        assert_eq!(
            res,
            vec![Term::Tuple(vec![
                Term::Atom(atom("c")),
                int(1),
                i64_to_term(start + 10),
            ])]
        );
    }

    #[test]
    fn replay_counter_replaces_record_when_result_is_negative() {
        // Existing record has non-matching record name, extra field, and negative counter -10.
        // Incrementing by +3 yields -7 < 0, so OTP replaces with {c, 1, 3}.
        let existing = Term::Tuple(vec![
            Term::Atom(atom("other")),
            int(1),
            Term::Integer(-10),
            Term::Atom(atom("extra")),
        ]);
        let res_pos = fold_disc_copies(
            TableType::Set,
            std::slice::from_ref(&existing),
            &[DclOp::UpdateCounter {
                tab: atom("c"),
                key: int(1),
                record_name: atom("c"),
                increment: 3,
            }],
        );
        assert_eq!(
            res_pos,
            vec![Term::Tuple(vec![Term::Atom(atom("c")), int(1), int(3)])]
        );

        // Incrementing +3 by -10 yields -7 < 0 -> replaced with {c, 1, 0}.
        let existing2 = Term::Tuple(vec![
            Term::Atom(atom("other")),
            int(1),
            int(3),
            Term::Atom(atom("extra")),
        ]);
        let res_neg = fold_disc_copies(
            TableType::Set,
            &[existing2],
            &[DclOp::UpdateCounter {
                tab: atom("c"),
                key: int(1),
                record_name: atom("c"),
                increment: -10,
            }],
        );
        assert_eq!(
            res_neg,
            vec![Term::Tuple(vec![Term::Atom(atom("c")), int(1), int(0)])]
        );
    }
}
