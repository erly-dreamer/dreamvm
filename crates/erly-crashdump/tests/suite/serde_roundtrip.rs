//! Serde round-trip tests under the `serde` feature.
//!
//! Validates that the crate's public projection types serialize and
//! deserialize as expected: term values, heap entries, process states,
//! memory statistics, parse warnings, and the warning-tag wire names.
//! The identity types themselves (`Atom`, `Pid`, `Port`, `Ref`) get
//! their serde implementations from `erly-symbols` (per ADR 0014),
//! whose validation invariants are owned and tested in that crate.

use erly_crashdump::{
    HeapEntry, MapData, MemoryInfo, ParseWarning, ProcessState, TermValue, WarningTag, from_bytes,
};

fn read_fixture(name: &str) -> Vec<u8> {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name);
    std::fs::read(&path).unwrap_or_else(|e| panic!("failed to read fixture {:?}: {e}", path))
}

#[test]
fn term_value_roundtrip() {
    let t = TermValue::Tuple(vec![
        TermValue::Atom("hello".to_string()),
        TermValue::SmallInt(42),
        TermValue::HeapPointer(0xDEADBEEF),
    ]);
    let json = serde_json::to_string(&t).unwrap();
    let back: TermValue = serde_json::from_str(&json).unwrap();
    assert_eq!(t, back);
}

#[test]
fn heap_entry_map_roundtrip() {
    let e = HeapEntry::Map(MapData::Flat {
        size: 1,
        keys: TermValue::Atom("k".to_string()),
        values: vec![TermValue::SmallInt(1)],
    });
    let json = serde_json::to_string(&e).unwrap();
    let back: HeapEntry = serde_json::from_str(&json).unwrap();
    assert_eq!(e, back);
}

#[test]
fn process_state_serializes_as_variant() {
    let s = ProcessState::Running;
    let json = serde_json::to_string(&s).unwrap();
    assert_eq!(json, "\"Running\"");
    let back: ProcessState = serde_json::from_str(&json).unwrap();
    assert_eq!(s, back);
}

#[test]
fn memory_info_roundtrip() {
    let m = MemoryInfo {
        total: Some(1000),
        processes: Some(500),
        processes_used: Some(450),
        system: None,
        atom: None,
        atom_used: None,
        binary: None,
        code: None,
        ets: Some(100),
        other: vec![("custom".to_string(), 42)],
    };
    let json = serde_json::to_string(&m).unwrap();
    let back: MemoryInfo = serde_json::from_str(&json).unwrap();
    assert_eq!(m.total, back.total);
    assert_eq!(m.other, back.other);
}

#[test]
fn header_serializes_from_real_fixture() {
    let bytes = read_fixture("minimal.dump");
    let cd = from_bytes(&bytes).expect("minimal.dump should parse");
    let json = serde_json::to_string(&cd.header).expect("header should serialize");
    // Should contain the slogan as a top-level string.
    assert!(json.contains("\"test crash\""));
    assert!(json.contains("\"taints\""));
}

#[test]
fn warning_tag_serializes_as_snake_case_variant() {
    // Wire stability check: the serde JSON names derive from the variant
    // identifiers in snake_case, which differs from the dump-source
    // section tags used by `as_str`/`Display` (`mod`, `proc`). Both
    // label sets are part of their respective surfaces.
    assert_eq!(
        serde_json::to_string(&WarningTag::Atoms).unwrap(),
        "\"atoms\""
    );
    assert_eq!(
        serde_json::to_string(&WarningTag::LoadedModule).unwrap(),
        "\"loaded_module\""
    );
    assert_eq!(
        serde_json::to_string(&WarningTag::VisibleNode).unwrap(),
        "\"visible_node\""
    );
}

#[test]
fn parse_warning_roundtrip() {
    // ParseWarning was the load-bearing reason the &'static str tag turned
    // into a closed enum: the previous shape did not deserialize under the
    // CrashDump<'a> `'de: 'a` bound.
    let w = ParseWarning {
        tag: WarningTag::Memory,
        line: 7,
        detail: "value \"abc\" is not a valid u64 for key \"total\"".to_string(),
    };
    let json = serde_json::to_string(&w).unwrap();
    let back: ParseWarning = serde_json::from_str(&json).unwrap();
    assert_eq!(w, back);
}
