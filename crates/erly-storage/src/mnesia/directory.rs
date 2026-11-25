//! Directory walker. Reads a mnesia data directory from disk via
//! [`std::fs`], parses the schema, classifies tables, and surfaces
//! a per-table reader.

use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::path::{Path, PathBuf};

use crate::dets::DetsObject;
use erly_etf::{BigInt, Sign, Term};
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
        let records = if dcd_path.exists() {
            let bytes = read_file(&dcd_path)?;
            parse_dcd_for(&bytes, &cstruct.name)?
        } else {
            Vec::new()
        };

        // OTP's dcd2ets/2 (mnesia_log.erl:942-994) loads the DCD into
        // the table first (insert_dcdchunk, :975-976) and only then
        // reads the DCL via load_dcl/2; a DCL that is missing or
        // unreadable contributes zero ops (:992-993) without discarding
        // the already-loaded DCD. Mirror that best-effort behaviour: a
        // DCL read/parse failure surfaces as a typed value in
        // `dcl_recovery` rather than discarding the DCD `records`.
        let dcl_path = self.root.join(format!("{}.DCL", cstruct.name));
        let (ops, dcl_recovery) = if dcl_path.exists() {
            match read_file(&dcl_path).and_then(|bytes| parse_dcl_for(&bytes, &cstruct.name)) {
                Ok(ops) => (ops, None),
                Err(err) => (Vec::new(), Some(Box::new(err))),
            }
        } else {
            (Vec::new(), None)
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
        let objects = if dat_path.exists() {
            let bytes = read_file(&dat_path)?;
            parse_disc_only_for(&bytes, &cstruct.name)?
        } else {
            Vec::new()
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
    /// `mnesia_lib:tab2log/1`). Does not include `LATEST.LOG` or
    /// `PREVIOUS.LOG`, which are surfaced in their own flags.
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
        /// read does not discard the DCD `records`. When the DCL read
        /// or parse failed, the DCD records are still returned and the
        /// DCL error is surfaced here rather than swallowed; `ops` is
        /// then empty. `None` means the DCL read cleanly (or was
        /// absent, which OTP treats as zero ops at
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
    /// two independent keys. Whole *objects* (`delete_object`, and the
    /// `bag` write dedup) are compared with `=:=` in every table type.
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
    pub fn current_state(&self) -> Vec<Term> {
        match self {
            TableView::DiscCopies {
                table_type,
                records,
                ops,
                ..
            } => fold_disc_copies(*table_type, records, ops),
            TableView::DiscOnlyCopies { objects } => objects
                .iter()
                .map(|object| object.object().clone())
                .collect(),
            TableView::RamCopies | TableView::External { .. } => Vec::new(),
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
/// two distinct keys. `==` is exactly the relation
/// [`erly_etf::compare_terms`] reports as [`Ordering::Equal`], which is
/// also the comparator the `ordered_set` traversal sort uses, so key
/// identity and key order stay consistent.
///
/// Whole *objects* are compared with `=:=` in every table type (see
/// [`ReplayTable::remove_object`]); this split governs keys only.
fn same_key(table_type: TableType, left: &Term, right: &Term) -> bool {
    match table_type {
        TableType::OrderedSet => erly_etf::compare_terms(left, right) == Ordering::Equal,
        TableType::Set | TableType::Bag => left == right,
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
/// `set` / `bag` keep the O(1) hash index -- their `=:=` key equality is
/// exactly `Term`'s structural `Eq` / `Hash`. `ordered_set` needs `==`,
/// which no `Hash` impl can express (`1` and `1.0` are one key but hash
/// differently, and the same holds inside compound keys -- `{1}` and
/// `{1.0}` compare equal too), so it indexes into a [`BTreeMap`] ordered
/// by [`OrderedKey`]. Each entry owns one representative key term for its
/// equivalence class.
///
/// The `Comparing` lookups clone the probe key. Borrowed [`BTreeMap`]
/// lookup needs `OrderedKey: Borrow<Q>` with `Q: Ord`, and the only `Q`
/// on offer is `Term`, whose own `Ord` is the structural one this index
/// exists to override -- the borrowed search would take the wrong
/// branches. A `#[repr(transparent)]` view type would need `unsafe`,
/// which the workspace forbids. One key clone per op is the price, and it
/// falls only on `ordered_set`; the `set` / `bag` hash path is unchanged.
#[derive(Debug)]
enum KeyIndex {
    /// `set` / `bag`: keys identified with `=:=`.
    Matching(HashMap<Term, BTreeSet<usize>>),
    /// `ordered_set`: keys identified with `==`.
    Comparing(BTreeMap<OrderedKey, BTreeSet<usize>>),
}

impl KeyIndex {
    fn with_capacity(table_type: TableType, capacity: usize) -> Self {
        match table_type {
            TableType::OrderedSet => Self::Comparing(BTreeMap::new()),
            TableType::Set | TableType::Bag => Self::Matching(HashMap::with_capacity(capacity)),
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
                if let Some(indices) = map.get_mut(key) {
                    indices.insert(slot);
                } else {
                    map.insert(key.clone(), BTreeSet::from([slot]));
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
            Self::Matching(map) => map.get(key),
            Self::Comparing(map) => map.get(&OrderedKey(key.clone())),
        }
    }

    fn get_mut(&mut self, key: &Term) -> Option<&mut BTreeSet<usize>> {
        match self {
            Self::Matching(map) => map.get_mut(key),
            Self::Comparing(map) => map.get_mut(&OrderedKey(key.clone())),
        }
    }

    fn remove(&mut self, key: &Term) -> Option<BTreeSet<usize>> {
        match self {
            Self::Matching(map) => map.remove(key),
            Self::Comparing(map) => map.remove(&OrderedKey(key.clone())),
        }
    }

    /// Remove an entry, returning its representative key term alongside its
    /// slots so a caller that puts survivors back does not re-clone a key.
    fn remove_entry(&mut self, key: &Term) -> Option<(Term, BTreeSet<usize>)> {
        match self {
            Self::Matching(map) => map.remove_entry(key),
            Self::Comparing(map) => map
                .remove_entry(&OrderedKey(key.clone()))
                .map(|(owned, indices)| (owned.0, indices)),
        }
    }

    /// Re-insert an entry under a key term the caller already owns.
    fn reinsert(&mut self, key: Term, slots: BTreeSet<usize>) {
        match self {
            Self::Matching(map) => {
                map.insert(key, slots);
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
            Self::Matching(map) => Box::new(map.iter()),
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
            by_key: KeyIndex::with_capacity(table_type, records.len()),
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

    /// Remove every record `=:=` to `object`.
    ///
    /// Objects are compared structurally in *every* table type: OTP's
    /// `delete_object/2` matches a whole object with `=:=` regardless of
    /// the table's key equality, so an `ordered_set` holding `{t, 3.0, x}`
    /// is untouched by `delete_object({t, 3, x})` even though the keys
    /// compare equal (probed against OTP 29; pinned by the
    /// `ordered-set-numeric-keys` oracle fixture). Only the *candidate
    /// lookup* honours the table's key equality -- an `=:=` object
    /// necessarily has an `=:=` key, but the index entry it lives under may
    /// be named by a numerically-equal representative.
    fn remove_object(&mut self, object: &Term) {
        let key = record_key(object);
        let Some((owned_key, indices)) = self.by_key.remove_entry(key) else {
            return;
        };
        let mut survivors = BTreeSet::new();
        for slot in indices {
            if self.slots[slot].as_ref() == Some(object) {
                self.slots[slot] = None;
            } else {
                survivors.insert(slot);
            }
        }
        if !survivors.is_empty() {
            self.by_key.reinsert(owned_key, survivors);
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
                    // Dedup an identical object, then append. Distinct
                    // objects sharing the key coexist.
                    working.remove_object(value);
                    working.append(value.clone());
                }
            },
            DclOp::Delete { key, .. } => {
                working.remove_key(key);
            }
            DclOp::DeleteObject { value, .. } => {
                // mnesia `delete_object` removes the matching object.
                working.remove_object(value);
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
/// `mnesia_tm:do_update_op/3` (`mnesia_tm.erl:1910-1928`): a mnesia
/// counter record is `{RecName, Key, Integer}` with the counter at
/// element 3. When the record exists the counter is incremented (the
/// result asserted non-negative, so a would-be-negative result clamps
/// to 0); when it is absent -- or is not a counter-shaped record, so
/// OTP's `ets:update_counter` would throw -- mnesia inserts
/// `{RecName, Key, max(Incr, 0)}`.
///
/// Counter arithmetic is done in `i64`; mnesia counters are ETS
/// counters bounded to the native integer range, and the DCL decoder
/// already rejects bignum increments (`dcl.rs`).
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
            let next = cur.saturating_add(increment).max(0);
            if let Some(Term::Tuple(fields)) = &mut working.slots[slot] {
                fields[2] = i64_to_term(next);
            }
        }
        None => {
            // Absent key (or non-counter record at the key): OTP's
            // ets:update_counter throws and mnesia db_puts the initial
            // record, which for a set replaces any prior record there.
            working.remove_key(key);
            let initial = if increment < 0 { 0 } else { increment };
            working.append(Term::Tuple(vec![
                Term::Atom(record_name.clone()),
                key.clone(),
                i64_to_term(initial),
            ]));
        }
    }
}

/// Read an integer term as `i64`. `None` for non-integer terms and for
/// bignums outside the `i64` range (neither occurs for a real mnesia
/// counter element).
fn term_to_i64(term: &Term) -> Option<i64> {
    match term {
        Term::SmallInteger(n) => Some(i64::from(*n)),
        Term::Integer(n) => Some(i64::from(*n)),
        Term::BigInt(b) => bigint_to_i64(b),
        _ => None,
    }
}

fn bigint_to_i64(b: &BigInt) -> Option<i64> {
    // 7 base-256 digits = 56 bits, always fits i64 without touching the
    // sign bit; wider magnitudes are rejected rather than truncated.
    if b.digits.len() > 7 {
        return None;
    }
    let mut mag: i64 = 0;
    for (i, &d) in b.digits.iter().enumerate() {
        mag += i64::from(d) << (8 * i);
    }
    Some(match b.sign {
        Sign::Positive => mag,
        Sign::Negative => -mag,
    })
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
    let root = path.as_ref().to_path_buf();
    let schema_path = root.join("schema.DAT");
    if !schema_path.exists() {
        return Err(MnesiaError::SchemaMissing { root });
    }

    let schema_bytes = read_file(&schema_path)?;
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

fn read_file(path: &Path) -> Result<Vec<u8>, MnesiaError> {
    fs::read(path).map_err(|source| MnesiaError::Io {
        path: path.to_path_buf(),
        source,
    })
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

    /// The former whole-table-scan fold, retained as a behavioral oracle for
    /// the indexed implementation.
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
                        // Whole-object `=:=`, in every table type.
                        working.retain(|record| record != value);
                        working.push(value.clone());
                    }
                },
                DclOp::Delete { key, .. } => {
                    working.retain(|record| !same_key(table_type, record_key(record), key));
                }
                DclOp::DeleteObject { value, .. } => {
                    working.retain(|record| record != value);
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
                let next = current.saturating_add(increment).max(0);
                if let Term::Tuple(fields) = &mut working[index] {
                    fields[2] = i64_to_term(next);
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
}
