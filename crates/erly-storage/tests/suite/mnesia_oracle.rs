//! Differential oracle (ADR 0008 / 0010) for the erly-storage mnesia reader.
//!
//! The probe drives `mnesia:start/0` against each fixture
//! directory, calls `mnesia:dirty_match_object/1` per user table,
//! and emits each record's `term_to_binary/1` as a hex string. We
//! open the same directory with `erly_storage::mnesia::open`, walk
//! `read_table`, and compare sorted hex multisets after re-encoding
//! through `erly_etf::encode_with_prefix`.
//!
//! The oracle pins:
//! - per (fixture, table): table_type, storage, sorted-hex
//!   records (membership and multiplicity; record order is not
//!   asserted here).
//! - per fixture: declared table count and the recorded file
//!   roster, asserted against the committed directory contents.

use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;

use erly_etf::Term;
use erly_storage::mnesia::{AccessMode, DclOp, MnesiaDirectory, Storage, TableType, TableView};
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
        /// The recorded fixture-directory inventory (sorted
        /// basenames at capture time), asserted against the
        /// committed directory contents by the Dir arm below.
        files: Vec<String>,
    },
}

fn fixtures_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/mnesia")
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
/// folding the DCL ops over the DCD snapshot. Delegates to the
/// library's [`TableView::current_state`], the single fold
/// implementation, so these fold tests and the differential oracle
/// exercise the same code path (mirroring mnesia's
/// `mnesia_log:dcd2ets/2` + `load_dcl/2`, record key at slot 2).
fn fold_disc_copies(table_type: TableType, records: &[Term], ops: &[DclOp]) -> Vec<Term> {
    TableView::DiscCopies {
        table_type,
        records: records.to_vec(),
        ops: ops.to_vec(),
        dcl_recovery: None,
    }
    .current_state()
    .expect("dcl_recovery is None")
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
            assert_eq!(fields[0], small_atom("counters"), "record name preserved");
            assert_eq!(fields[1], small_atom("hits"), "key preserved");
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
            assert_eq!(fields[0], small_atom("counters"), "record name preserved");
            assert_eq!(fields[1], small_atom("hits"), "key preserved");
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
            assert_eq!(fields[0], small_atom("counters"), "record name");
            assert_eq!(fields[1], small_atom("hits"), "key");
            assert_eq!(
                fields[2],
                integer(0),
                "initial value = 0 for negative increment"
            );
        }
        other => panic!("expected 3-tuple, got {other:?}"),
    }
}

// set: a Write replacing a same-key record, then a Delete removing a
// different key. The replacement wins and the deleted key is gone.
#[test]
fn fold_set_write_replaces_same_key_and_delete_removes() {
    let records = vec![
        Term::Tuple(vec![small_atom("t"), integer(1), small_atom("old")]),
        Term::Tuple(vec![small_atom("t"), integer(2), small_atom("keep")]),
    ];
    let ops = vec![
        // Replace key 1's record.
        DclOp::Write {
            tab: "t".parse().unwrap(),
            key: integer(1),
            value: Term::Tuple(vec![small_atom("t"), integer(1), small_atom("new")]),
        },
        // Delete key 2.
        DclOp::Delete {
            tab: "t".parse().unwrap(),
            key: integer(2),
            value: Term::Nil,
        },
    ];
    let result = fold_disc_copies(TableType::Set, &records, &ops);
    // One record, and it is the write replacement for key 1; the count
    // and identity together prove the deleted key 2 is gone.
    assert_eq!(result.len(), 1, "one record after replace + delete");
    assert_eq!(
        result[0],
        Term::Tuple(vec![small_atom("t"), integer(1), small_atom("new")]),
        "the write replacement won for key 1"
    );
}

// bag: two objects sharing a key, then a DeleteObject removing one.
// The other survives (bag keeps distinct objects per key).
#[test]
fn fold_bag_delete_object_keeps_other_same_key_object() {
    let obj_a = Term::Tuple(vec![small_atom("t"), integer(1), small_atom("a")]);
    let obj_b = Term::Tuple(vec![small_atom("t"), integer(1), small_atom("b")]);
    let records = vec![obj_a.clone(), obj_b.clone()];
    let ops = vec![DclOp::DeleteObject {
        tab: "t".parse().unwrap(),
        key: integer(1),
        value: obj_a.clone(),
    }];
    let result = fold_disc_copies(TableType::Bag, &records, &ops);
    // One record, and it is the non-deleted object; the count and
    // identity together prove the delete_object target is gone.
    assert_eq!(result.len(), 1, "one of two same-key objects survives");
    assert_eq!(result[0], obj_b, "the non-deleted object survives");
}

// ordered_set: out-of-order writes fold to the full membership,
// re-sorted by key in Erlang standard term order via the canonical
// `erly_etf::compare_terms`. Keys here are small integers, written
// 3, 1, 2; the current-state view returns them 1, 2, 3.
// Cross-representation ordering (integer vs float keys of equal
// value) is exercised separately by the replay property in
// `crate::mnesia::directory`'s tests, whose key generator mixes
// both representations.
#[test]
fn fold_ordered_set_sorts_by_key() {
    let records: Vec<Term> = vec![];
    let ops = vec![
        DclOp::Write {
            tab: "t".parse().unwrap(),
            key: integer(3),
            value: Term::Tuple(vec![small_atom("t"), integer(3), small_atom("c")]),
        },
        DclOp::Write {
            tab: "t".parse().unwrap(),
            key: integer(1),
            value: Term::Tuple(vec![small_atom("t"), integer(1), small_atom("a")]),
        },
        DclOp::Write {
            tab: "t".parse().unwrap(),
            key: integer(2),
            value: Term::Tuple(vec![small_atom("t"), integer(2), small_atom("b")]),
        },
    ];
    let result = fold_disc_copies(TableType::OrderedSet, &records, &ops);
    let expected: Vec<Term> = [(1, "a"), (2, "b"), (3, "c")]
        .into_iter()
        .map(|(k, v)| Term::Tuple(vec![small_atom("t"), integer(k), small_atom(v)]))
        .collect();
    assert_eq!(
        result, expected,
        "ordered_set records are sorted ascending by key term order"
    );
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
            let dir = erly_storage::mnesia::open(&path)
                .unwrap_or_else(|e| panic!("opening {fixture}: {e}"));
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

                if let TableView::DiscCopies { dcl_recovery, .. } = &view {
                    assert!(
                        dcl_recovery.is_none(),
                        "{fixture}/{table}: unexpected DCL recovery error: {dcl_recovery:?}"
                    );
                }
                // Exercise the library's committed-snapshot fold
                // (`current_state`) against the OTP oracle rather than a
                // test-local reimplementation. `current_state` collapses
                // the DCD + DCL redo log for disc_copies and returns the
                // stored objects for disc_only_copies; ram/external hold
                // no on-disk state. Ordering is normalised below by
                // sorting the hex strings on both sides.
                let our_hex: Vec<String> = view
                    .current_state()
                    .unwrap_or_else(|e| panic!("{fixture}/{table}: current_state failed: {e}"))
                    .iter()
                    .map(|t| hex(&erly_etf::encode_with_prefix(t)))
                    .collect();

                let mut our_sorted = our_hex;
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
                // through erly_etf, and the result must match the
                // oracle's recorded term_to_binary/1 of OTP's field
                // value. Absent fields decode to Term::Nil, which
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
                // The committed rows cover the three native replica
                // classes (disc_copies, disc_only_copies, ram_copies)
                // as recorded at capture time. External-backend and
                // absent-node (`unknown`) answers have no differential
                // row; the unit tests
                // `storage_for_node_reaches_every_external_backend` and
                // `storage_for_node_unknown_node_is_none` (in
                // `crate::mnesia::cstruct`) pin those.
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
                files,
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
                // Custody: the recorded roster must equal the committed
                // directory contents, so a file added to or removed from
                // a fixture without an oracle refresh fails here.
                let mut on_disk: Vec<String> = fs::read_dir(dir.root())
                    .unwrap_or_else(|e| panic!("{fixture}: reading directory: {e}"))
                    .map(|e| {
                        e.expect("dir entry")
                            .file_name()
                            .to_string_lossy()
                            .into_owned()
                    })
                    .collect();
                on_disk.sort();
                assert_eq!(
                    &on_disk, files,
                    "{fixture}: directory inventory drifted from the recorded roster"
                );
            }
        }
    }
}
