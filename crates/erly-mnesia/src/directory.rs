//! Directory walker. Reads a mnesia data directory from disk via
//! [`std::fs`], parses the schema, classifies tables, and surfaces
//! a per-table reader.

use std::fs;
use std::path::{Path, PathBuf};

use erly_dets::DetsObject;
use erly_etf::{BigInt, Sign, Term};
use erly_symbols::Atom;

use crate::cstruct::{Cstruct, Schema, Storage, TableType};
use crate::dcd::parse_dcd_for;
use crate::dcl::{DclOp, parse_dcl_for};
use crate::disc_only::parse_disc_only_for;
use crate::error::MnesiaError;
use crate::schema::parse_schema;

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
    /// [`parse_dcd`]: crate::parse_dcd
    /// [`parse_dcl`]: crate::parse_dcl
    /// [`parse_disc_only`]: crate::parse_disc_only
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
            TableView::DiscOnlyCopies { objects } => {
                objects.iter().map(|o| o.object.clone()).collect()
            }
            TableView::RamCopies | TableView::External { .. } => Vec::new(),
        }
    }
}

/// Extract a mnesia record's key: the tuple element at slot 2 (0-based
/// index 1), mnesia's fixed `keypos`. Non-tuple or too-short terms
/// (which real mnesia records are never) key on themselves.
fn record_key(record: &Term) -> Term {
    match record {
        Term::Tuple(fields) if fields.len() >= 2 => fields[1].clone(),
        _ => record.clone(),
    }
}

/// Fold the DCL op stream over the DCD snapshot, reproducing a
/// `disc_copies` table's committed records. See
/// [`TableView::current_state`] for the OTP precedent and semantics.
fn fold_disc_copies(table_type: TableType, records: &[Term], ops: &[DclOp]) -> Vec<Term> {
    // A working list seeded from the DCD snapshot, mutated by each op
    // in on-disk order. A Vec (rather than a keyed map) preserves the
    // deterministic first-seen order the current-state view promises
    // for `set` / `bag`; `ordered_set` is re-sorted by key below.
    let mut working: Vec<Term> = records.to_vec();
    for op in ops {
        match op {
            DclOp::Write { key, value, .. } => match table_type {
                TableType::Set | TableType::OrderedSet => {
                    // Replace a same-key record in place (preserving its
                    // position); append when the key is new. A
                    // well-formed set/ordered_set holds at most one
                    // record per key.
                    match working.iter().position(|r| record_key(r) == *key) {
                        Some(i) => working[i] = value.clone(),
                        None => working.push(value.clone()),
                    }
                }
                TableType::Bag => {
                    // Dedup an identical object, then append. Distinct
                    // objects sharing the key coexist.
                    working.retain(|r| r != value);
                    working.push(value.clone());
                }
            },
            DclOp::Delete { key, .. } => {
                working.retain(|r| record_key(r) != *key);
            }
            DclOp::DeleteObject { value, .. } => {
                // mnesia `delete_object` removes the matching object.
                working.retain(|r| r != value);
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
    }
    // `ordered_set` traverses records in Erlang standard term order of
    // the key (keypos 2, 0-based index 1), via the canonical
    // `erly_etf::compare_terms`. `set` / `bag` carry no order guarantee
    // and keep the first-seen fold order. A well-formed ordered_set
    // holds one record per key, so the key sort needs no tie-break.
    if matches!(table_type, TableType::OrderedSet) {
        working.sort_by(|a, b| erly_etf::compare_terms(&record_key(a), &record_key(b)));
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
fn apply_update_counter(working: &mut Vec<Term>, key: &Term, record_name: &Atom, increment: i64) {
    let existing =
        working
            .iter()
            .position(|r| record_key(r) == *key)
            .and_then(|idx| match &working[idx] {
                Term::Tuple(fields) if fields.len() >= 3 => {
                    term_to_i64(&fields[2]).map(|cur| (idx, cur))
                }
                _ => None,
            });
    match existing {
        Some((idx, cur)) => {
            let next = cur.saturating_add(increment).max(0);
            if let Term::Tuple(fields) = &mut working[idx] {
                fields[2] = i64_to_term(next);
            }
        }
        None => {
            // Absent key (or non-counter record at the key): OTP's
            // ets:update_counter throws and mnesia db_puts the initial
            // record, which for a set replaces any prior record there.
            working.retain(|r| record_key(r) != *key);
            let initial = if increment < 0 { 0 } else { increment };
            working.push(Term::Tuple(vec![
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
        let mut digits = Vec::new();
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
    // list but its meaning in a forensic scan is ambiguous; see
    // docs/crates/erly-mnesia.md Open Questions.
    let suffixes = [".TMP", ".BUPTMP", ".RET", ".DMP"];
    suffixes.iter().any(|suffix| name.ends_with(suffix))
}

fn read_file(path: &Path) -> Result<Vec<u8>, MnesiaError> {
    fs::read(path).map_err(|source| MnesiaError::Io {
        path: path.to_path_buf(),
        source,
    })
}
