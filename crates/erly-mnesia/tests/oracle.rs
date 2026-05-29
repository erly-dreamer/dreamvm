//! Differential oracle (ADR 0008 / 0010) for erly-mnesia.
//!
//! The probe drives `mnesia:start/0` against each fixture
//! directory, calls `mnesia:dirty_match_object/1` per user table,
//! and emits each record's `term_to_binary/1` as a hex string. We
//! open the same directory with `erly_mnesia::open`, walk
//! `read_table`, and compare hex-for-hex after re-encoding through
//! `erly_etf::encode_with_prefix`.
//!
//! The oracle pins:
//! - per (fixture, table): table_type, storage, sorted-hex
//!   records.
//! - per fixture: declared table count and the sorted basenames
//!   of files present in the directory.

use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;

use erly_dets::DetsObject;
use erly_etf::Term;
use erly_mnesia::{AccessMode, DclOp, MnesiaDirectory, Storage, TableType, TableView};
use erly_symbols::Atom;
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
    #[serde(rename = "cstruct")]
    Cstruct {
        fixture: String,
        table: String,
        access_mode: String,
        load_order: i64,
        majority: bool,
        local_content: bool,
        snmp_hex: String,
        user_properties_hex: String,
        frag_properties_hex: String,
        storage_properties_hex: String,
    },
    #[serde(rename = "node")]
    Node {
        fixture: String,
        table: String,
        node: String,
        storage: String,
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

fn access_mode_str(m: AccessMode) -> &'static str {
    match m {
        AccessMode::ReadWrite => "read_write",
        AccessMode::ReadOnly => "read_only",
    }
}

/// Render `storage_for_node`'s answer the way OTP's
/// `mnesia_lib:storage_type_at_node/2` renders it: each native class
/// by its atom name, an external backend by its alias atom, and a
/// node holding no replica as `unknown`.
fn storage_for_node_str(s: Option<&Storage>) -> String {
    match s {
        None => "unknown".to_string(),
        Some(Storage::RamCopies { .. }) => "ram_copies".to_string(),
        Some(Storage::DiscCopies { .. }) => "disc_copies".to_string(),
        Some(Storage::DiscOnlyCopies { .. }) => "disc_only_copies".to_string(),
        Some(Storage::External { backend, .. }) => backend.as_str().to_string(),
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
            DclOp::UpdateCounter {
                key,
                record_name,
                increment,
                ..
            } => {
                // OTP semantics from mnesia_log.erl:1011-1024:
                // attempt ets:update_counter(Tab, Key, Incr); on
                // missing key (record does not exist) insert
                // {RecName, Key, 0} when increment is negative,
                // or {RecName, Key, Incr} when positive.
                let new_val = if let Some(entry) = by_key.get_mut(key) {
                    // Key exists: find the record and update slot 3.
                    if let Some(Term::Tuple(fields)) = entry.first_mut()
                        && fields.len() >= 3
                    {
                        let cur = term_to_i64(&fields[2]);
                        let next = cur + increment;
                        let next = if next < 0 { 0 } else { next };
                        fields[2] = i64_to_term(next);
                    }
                    None
                } else {
                    // Key absent: insert initial record.
                    let initial = if *increment < 0 { 0i64 } else { *increment };
                    Some(Term::Tuple(vec![
                        Term::Atom(record_name.clone()),
                        key.clone(),
                        i64_to_term(initial),
                    ]))
                };
                if let Some(record) = new_val {
                    by_key.insert(key.clone(), vec![record]);
                }
            }
            DclOp::ClearTable { .. } => {
                by_key.clear();
            }
        }
    }
    let mut all: Vec<Term> = by_key.into_values().flatten().collect();
    // Sort by encoded bytes so the comparison with the oracle's
    // sorted-hex array is stable.
    all.sort_by_key(erly_etf::encode_with_prefix);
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

fn term_to_i64(term: &Term) -> i64 {
    match term {
        Term::SmallInteger(n) => i64::from(*n),
        Term::Integer(n) => i64::from(*n),
        _ => 0,
    }
}

fn i64_to_term(n: i64) -> Term {
    if let Ok(v) = u8::try_from(n) {
        Term::SmallInteger(v)
    } else if let Ok(v) = i32::try_from(n) {
        Term::Integer(v)
    } else {
        // Counter values outside i32 range are unusual; SmallInteger
        // and Integer cover the vast majority of real mnesia counters.
        Term::Integer(n as i32)
    }
}

fn small_atom(name: &str) -> Term {
    Term::Atom(name.parse().unwrap())
}

fn integer(n: i32) -> Term {
    if (0..=255).contains(&n) {
        Term::SmallInteger(n as u8)
    } else {
        Term::Integer(n)
    }
}

/// update_counter fold semantics from mnesia_log.erl:1011-1024:
/// - If the key exists: add increment, clamp to 0 on underflow.
/// - If the key is absent and increment >= 0: insert {RecName, Key, Incr}.
/// - If the key is absent and increment < 0: insert {RecName, Key, 0}.
#[test]
fn fold_update_counter_increments_existing_record() {
    // DCD snapshot: {counters, hits, 10}
    let records = vec![Term::Tuple(vec![
        small_atom("counters"),
        small_atom("hits"),
        integer(10),
    ])];
    // DCL: update_counter hits by +5
    let ops = vec![DclOp::UpdateCounter {
        tab: "counters".parse().unwrap(),
        key: small_atom("hits"),
        record_name: "counters".parse().unwrap(),
        increment: 5,
    }];
    let result = fold_disc_copies(TableType::Set, &records, &ops);
    assert_eq!(result.len(), 1, "still one record");
    match &result[0] {
        Term::Tuple(fields) if fields.len() == 3 => {
            assert_eq!(fields[2], integer(15), "counter incremented to 15");
        }
        other => panic!("expected 3-tuple, got {other:?}"),
    }
}

#[test]
fn fold_update_counter_clamps_underflow_to_zero() {
    // DCD snapshot: {counters, hits, 3}
    let records = vec![Term::Tuple(vec![
        small_atom("counters"),
        small_atom("hits"),
        integer(3),
    ])];
    // DCL: update_counter hits by -10 (would underflow)
    let ops = vec![DclOp::UpdateCounter {
        tab: "counters".parse().unwrap(),
        key: small_atom("hits"),
        record_name: "counters".parse().unwrap(),
        increment: -10,
    }];
    let result = fold_disc_copies(TableType::Set, &records, &ops);
    assert_eq!(result.len(), 1, "still one record");
    match &result[0] {
        Term::Tuple(fields) if fields.len() == 3 => {
            assert_eq!(fields[2], integer(0), "counter clamped to 0 on underflow");
        }
        other => panic!("expected 3-tuple, got {other:?}"),
    }
}

#[test]
fn fold_update_counter_inserts_with_positive_incr_on_missing_key() {
    // OTP: on missing key with positive increment, inserts {RecName, Key, Incr}.
    let records: Vec<Term> = vec![];
    let ops = vec![DclOp::UpdateCounter {
        tab: "counters".parse().unwrap(),
        key: small_atom("hits"),
        record_name: "counters".parse().unwrap(),
        increment: 7,
    }];
    let result = fold_disc_copies(TableType::Set, &records, &ops);
    assert_eq!(result.len(), 1, "record inserted for missing key");
    match &result[0] {
        Term::Tuple(fields) if fields.len() == 3 => {
            assert_eq!(fields[0], small_atom("counters"), "record name");
            assert_eq!(fields[1], small_atom("hits"), "key");
            assert_eq!(fields[2], integer(7), "initial value = increment");
        }
        other => panic!("expected 3-tuple, got {other:?}"),
    }
}

#[test]
fn fold_update_counter_inserts_zero_on_negative_incr_for_missing_key() {
    // OTP: on missing key with negative increment, inserts {RecName, Key, 0}.
    let records: Vec<Term> = vec![];
    let ops = vec![DclOp::UpdateCounter {
        tab: "counters".parse().unwrap(),
        key: small_atom("hits"),
        record_name: "counters".parse().unwrap(),
        increment: -5,
    }];
    let result = fold_disc_copies(TableType::Set, &records, &ops);
    assert_eq!(result.len(), 1, "record inserted for missing key");
    match &result[0] {
        Term::Tuple(fields) if fields.len() == 3 => {
            assert_eq!(
                fields[2],
                integer(0),
                "initial value = 0 for negative increment"
            );
        }
        other => panic!("expected 3-tuple, got {other:?}"),
    }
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
            OracleEntry::Table { fixture, .. }
            | OracleEntry::Cstruct { fixture, .. }
            | OracleEntry::Node { fixture, .. }
            | OracleEntry::Dir { fixture, .. } => fixture,
        };
        if !openers.contains_key(fixture) {
            let path = dirs.join(fixture);
            let dir = erly_mnesia::open(&path).unwrap_or_else(|e| panic!("opening {fixture}: {e}"));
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
                    (
                        TableView::DiscCopies {
                            records,
                            ops,
                            dcl_recovery,
                        },
                        _,
                    ) => {
                        assert!(
                            dcl_recovery.is_none(),
                            "{fixture}/{table}: unexpected DCL recovery error: {dcl_recovery:?}"
                        );
                        let folded = fold_disc_copies(cstruct.table_type, records, ops);
                        folded
                            .iter()
                            .map(|t| hex(&erly_etf::encode_with_prefix(t)))
                            .collect()
                    }
                    (TableView::DiscOnlyCopies { objects }, _) => {
                        let mut hexes: Vec<String> = objects
                            .iter()
                            .map(|o| hex(&erly_etf::encode_with_prefix(&dets_object_to_term(o))))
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
            OracleEntry::Cstruct {
                fixture,
                table,
                access_mode,
                load_order,
                majority,
                local_content,
                snmp_hex,
                user_properties_hex,
                frag_properties_hex,
                storage_properties_hex,
            } => {
                let dir = openers.get(fixture).unwrap();
                let name: Atom = table.parse().expect("valid atom name");
                let cstruct = dir
                    .schema()
                    .get(&name)
                    .unwrap_or_else(|| panic!("{fixture}: schema missing table `{table}`"));

                assert_eq!(
                    access_mode_str(cstruct.access_mode),
                    access_mode,
                    "{fixture}/{table}: access_mode mismatch"
                );
                assert_eq!(
                    cstruct.load_order, *load_order,
                    "{fixture}/{table}: load_order mismatch"
                );
                assert_eq!(
                    cstruct.majority, *majority,
                    "{fixture}/{table}: majority mismatch"
                );
                assert_eq!(
                    cstruct.local_content, *local_content,
                    "{fixture}/{table}: local_content mismatch"
                );

                // The four open-shape fields are compared as
                // term_to_binary hex: erly re-encodes its decoded Term
                // through erly_etf and must match OTP's stored bytes
                // exactly. Absent fields decode to Term::Nil, which
                // OTP also stores as [] (836a), so the comparison holds
                // for both the populated and the default case.
                assert_eq!(
                    hex(&erly_etf::encode_with_prefix(&cstruct.snmp)),
                    *snmp_hex,
                    "{fixture}/{table}: snmp term_to_binary mismatch"
                );
                assert_eq!(
                    hex(&erly_etf::encode_with_prefix(&cstruct.user_properties)),
                    *user_properties_hex,
                    "{fixture}/{table}: user_properties term_to_binary mismatch"
                );
                assert_eq!(
                    hex(&erly_etf::encode_with_prefix(&cstruct.frag_properties)),
                    *frag_properties_hex,
                    "{fixture}/{table}: frag_properties term_to_binary mismatch"
                );
                assert_eq!(
                    hex(&erly_etf::encode_with_prefix(&cstruct.storage_properties)),
                    *storage_properties_hex,
                    "{fixture}/{table}: storage_properties term_to_binary mismatch"
                );
            }
            OracleEntry::Node {
                fixture,
                table,
                node,
                storage,
            } => {
                let dir = openers.get(fixture).unwrap();
                let name: Atom = table.parse().expect("valid atom name");
                let cstruct = dir
                    .schema()
                    .get(&name)
                    .unwrap_or_else(|| panic!("{fixture}: schema missing table `{table}`"));
                let node_atom: Atom = node.parse().expect("valid node atom");
                let classified = cstruct.storage_for_node(&node_atom);
                assert_eq!(
                    &storage_for_node_str(classified.as_ref()),
                    storage,
                    "{fixture}/{table}: storage_for_node({node}) mismatch \
                     (OTP says `{storage}`)"
                );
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
