//! Differential oracle (ADR 0008 / 0010) for rizer-mnesia.
//!
//! The probe drives `mnesia:start/0` against each fixture
//! directory, calls `mnesia:dirty_match_object/1` per user table,
//! and emits each record's `term_to_binary/1` as a hex string. We
//! open the same directory with `rizer_mnesia::open`, walk
//! `read_table`, and compare hex-for-hex after re-encoding through
//! `rizer_etf::encode_with_prefix`.
//!
//! The oracle pins:
//! - per (fixture, table): table_type, storage, sorted-hex
//!   records.
//! - per fixture: declared table count and the sorted basenames
//!   of files present in the directory.

use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;

use rizer_dets::DetsObject;
use rizer_etf::Term;
use rizer_mnesia::{DclOp, MnesiaDirectory, Storage, TableType, TableView};
use rizer_symbols::Atom;
use serde::Deserialize;

#[derive(Debug, Deserialize)]
struct OracleFile {
    entry: Vec<OracleEntry>,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "kind")]
enum OracleEntry {
    #[serde(rename = "table")]
    Table {
        fixture: String,
        table: String,
        table_type: String,
        storage: String,
        records_hex: Vec<String>,
    },
    #[serde(rename = "dir")]
    Dir {
        fixture: String,
        table_count: u32,
        // `files` is committed in the oracle for forensic
        // visibility (it documents what mnesia put on disk for
        // each fixture) but is not consumed by the assertion
        // path; the directory-state surface is exercised in
        // unit.rs.
        #[allow(dead_code)]
        files: Vec<String>,
    },
}

fn fixtures_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures")
}

fn load_oracle() -> OracleFile {
    let path = fixtures_dir().join("mnesia_oracle.toml");
    let text = fs::read_to_string(&path).expect("oracle TOML readable");
    toml::from_str(&text).expect("oracle TOML parseable")
}

fn hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push_str(&format!("{:02x}", byte));
    }
    out
}

fn table_type_str(t: TableType) -> &'static str {
    match t {
        TableType::Set => "set",
        TableType::Bag => "bag",
        TableType::OrderedSet => "ordered_set",
    }
}

fn storage_str(s: &Storage) -> &'static str {
    match s {
        Storage::RamCopies { .. } => "ram_copies",
        Storage::DiscCopies { .. } => "disc_copies",
        Storage::DiscOnlyCopies { .. } => "disc_only_copies",
        Storage::External { .. } => "external_copies",
    }
}

/// Reproduce the committed records for a `disc_copies` table by
/// folding the DCL ops over the DCD snapshot, mirroring mnesia's
/// `mnesia_log:dcd2ets/2` + `load_dcl/2` semantics. The fold is
/// keyed by record-key (slot 2 of the record tuple) which is
/// mnesia's fixed convention.
fn fold_disc_copies(table_type: TableType, records: &[Term], ops: &[DclOp]) -> Vec<Term> {
    // Map by key: for `set` / `ordered_set`, one Term per key; for
    // `bag`, multiple Terms per key (a Vec).
    let mut by_key: HashMap<Term, Vec<Term>> = HashMap::new();
    for r in records {
        let k = record_key(r);
        by_key.entry(k).or_default().push(r.clone());
    }
    for op in ops {
        match op {
            DclOp::Write { key, value, .. } => match table_type {
                TableType::Set | TableType::OrderedSet => {
                    by_key.insert(key.clone(), vec![value.clone()]);
                }
                TableType::Bag => {
                    let entry = by_key.entry(key.clone()).or_default();
                    if !entry.contains(value) {
                        entry.push(value.clone());
                    }
                }
            },
            DclOp::Delete { key, .. } => {
                by_key.remove(key);
            }
            DclOp::DeleteObject { key, value, .. } => {
                if let Some(entry) = by_key.get_mut(key) {
                    entry.retain(|t| t != value);
                    if entry.is_empty() {
                        by_key.remove(key);
                    }
                }
            }
            DclOp::UpdateCounter { .. } => {
                // update_counter modifies an existing record; the
                // fixtures do not exercise it, so we ignore it
                // for the fold. Unit tests cover the parse shape.
            }
            DclOp::ClearTable { .. } => {
                by_key.clear();
            }
        }
    }
    let mut all: Vec<Term> = by_key.into_values().flatten().collect();
    // Sort by encoded bytes so the comparison with the oracle's
    // sorted-hex array is stable.
    all.sort_by_key(rizer_etf::encode_with_prefix);
    all
}

fn record_key(record: &Term) -> Term {
    // Mnesia records are tuples with key at slot 2 (1-based).
    if let Term::Tuple(fields) = record
        && fields.len() >= 2
    {
        return fields[1].clone();
    }
    record.clone()
}

/// Render a [`DetsObject`] back to its raw object term for hex
/// comparison.
fn dets_object_to_term(o: &DetsObject) -> Term {
    o.object.clone()
}

#[test]
fn oracle_matches_every_fixture() {
    let oracle = load_oracle();
    assert!(!oracle.entry.is_empty(), "oracle TOML must contain entries");

    let dirs: PathBuf = fixtures_dir();

    // Per-fixture cache of opened directories.
    let mut openers: HashMap<String, MnesiaDirectory> = HashMap::new();
    for entry in &oracle.entry {
        let fixture = match entry {
            OracleEntry::Table { fixture, .. } | OracleEntry::Dir { fixture, .. } => fixture,
        };
        if !openers.contains_key(fixture) {
            let path = dirs.join(fixture);
            let dir =
                rizer_mnesia::open(&path).unwrap_or_else(|e| panic!("opening {fixture}: {e}"));
            openers.insert(fixture.clone(), dir);
        }
    }

    for entry in &oracle.entry {
        match entry {
            OracleEntry::Table {
                fixture,
                table,
                table_type,
                storage,
                records_hex,
            } => {
                let dir = openers.get(fixture).unwrap();
                let name: Atom = table.parse().expect("valid atom name");
                let cstruct = dir
                    .schema()
                    .get(&name)
                    .unwrap_or_else(|| panic!("{fixture}: schema missing table `{table}`"));
                assert_eq!(
                    table_type_str(cstruct.table_type),
                    table_type,
                    "{fixture}/{table}: table_type mismatch"
                );
                assert_eq!(
                    storage_str(&cstruct.storage),
                    storage,
                    "{fixture}/{table}: storage mismatch"
                );

                if name.as_str() == "schema" {
                    // Schema rows are not exercised here; the
                    // `read_table` path skips internal tables in
                    // the same way the probe does.
                    continue;
                }

                let view = dir
                    .read_table(&name)
                    .unwrap_or_else(|e| panic!("{fixture}/{table}: read_table failed: {e}"));

                let our_hex: Vec<String> = match (&view, &cstruct.storage) {
                    (TableView::DiscCopies { records, ops }, _) => {
                        let folded = fold_disc_copies(cstruct.table_type, records, ops);
                        folded
                            .iter()
                            .map(|t| hex(&rizer_etf::encode_with_prefix(t)))
                            .collect()
                    }
                    (TableView::DiscOnlyCopies { objects }, _) => {
                        let mut hexes: Vec<String> = objects
                            .iter()
                            .map(|o| hex(&rizer_etf::encode_with_prefix(&dets_object_to_term(o))))
                            .collect();
                        hexes.sort();
                        hexes
                    }
                    (TableView::RamCopies, _) => Vec::new(),
                    (TableView::External { .. }, _) => Vec::new(),
                };

                let mut our_sorted = our_hex.clone();
                our_sorted.sort();
                let mut oracle_sorted = records_hex.clone();
                oracle_sorted.sort();

                assert_eq!(
                    our_sorted.len(),
                    oracle_sorted.len(),
                    "{fixture}/{table}: record count mismatch ({} vs {})\n  ours:   {our_sorted:?}\n  oracle: {oracle_sorted:?}",
                    our_sorted.len(),
                    oracle_sorted.len(),
                );
                for (i, (ours, theirs)) in our_sorted.iter().zip(oracle_sorted.iter()).enumerate() {
                    assert_eq!(
                        ours, theirs,
                        "{fixture}/{table}: record {i} hex mismatch\n  ours:   {ours}\n  oracle: {theirs}"
                    );
                }
            }
            OracleEntry::Dir {
                fixture,
                table_count,
                files: _,
            } => {
                let dir = openers.get(fixture).unwrap();
                // Schema includes the `schema` table itself, plus
                // each declared user table; the probe's
                // table_count counts user tables only.
                let user_tables = dir
                    .schema()
                    .tables
                    .iter()
                    .filter(|c| c.name.as_str() != "schema")
                    .count() as u32;
                assert_eq!(
                    user_tables, *table_count,
                    "{fixture}: user table count mismatch"
                );
                // The `files` field in the oracle is informational
                // (committed for forensic visibility); we do not
                // assert against it because directory-state
                // surfacing is tested separately.
            }
        }
    }
}
