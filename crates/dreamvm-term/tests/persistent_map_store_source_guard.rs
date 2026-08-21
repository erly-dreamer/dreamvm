//! Source boundary for the detached persistent-map store authority.

#![cfg(feature = "term-heap-kernel-migration")]

use std::fs;
use std::path::Path;

#[test]
fn persistent_map_store_has_one_shared_hamt_authority() {
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    let store = fs::read_to_string(manifest.join("src/execution_word/persistent_map_store.rs"))
        .expect("persistent-map store source");
    let production = store
        .split_once("#[cfg(test)]\nmod tests")
        .map(|(production, _)| production)
        .expect("final persistent-map tests boundary");
    let kernel =
        fs::read_to_string(manifest.join("src/otp_hamt.rs")).expect("shared HAMT kernel source");

    for required in [
        "map: OtpHamtMap<PersistentRoot, PersistentRoot>",
        "MapKeyHasher64",
        "OtpHamtCursor<PersistentRoot, PersistentRoot>",
        ".physical_events()",
        "PersistentSemanticWorkspace",
        "SemanticObjectHeader::NativeRecord",
        "fn native_record_field_name(",
        "OtpHamtMap::build_preplanned",
    ] {
        assert!(
            production.contains(required),
            "persistent-map store must retain {required}"
        );
    }
    assert_eq!(
        production
            .matches("map: OtpHamtMap<PersistentRoot, PersistentRoot>")
            .count(),
        1,
        "the store has one physical HAMT owner"
    );

    for forbidden in [
        "RandomState",
        "HAMT_BITS",
        "HAMT_FANOUT",
        "HAMT_LEVELS",
        "PersistentKey",
        "PersistentNode",
        "PersistentCollision",
        "probe_entry",
        "rebuild_path",
        "Vec<Cursor",
        "Vec<CursorFrame",
        "OffHeapTerm",
        "ExecutionWord",
        "arena::",
    ] {
        assert!(
            !production.contains(forbidden),
            "old or parallel persistent-map authority survived as {forbidden}"
        );
    }
    assert!(!production.contains("imbl::"));
    assert!(
        production.contains(
            "type SemanticTable<K, V> = HashMap<K, V, BuildHasherDefault<MapKeyHasher64>>;"
        )
    );
    assert!(kernel.contains("pub(crate) struct OtpHamtMap<K, V>"));
    assert!(kernel.contains("const BITS_PER_LEVEL: u32 = 4;"));
    assert!(production.contains(
        "| PersistentMapTermFamily::NativeRecord => PersistentMapFamilyAdmission::FragmentCompound"
    ));
    assert!(!production.contains("NativeRecordSemanticKernel"));

    for definition in [
        "fn exact_semantic_hash<Source>",
        "fn exact_semantic_equal<Left, Right>",
        "fn exact_semantic_compare<Left, Right>",
    ] {
        let offset = store.find(definition).expect("test-only oracle definition");
        let prefix = &store[..offset];
        let preceding = prefix.lines().rev().find(|line| !line.trim().is_empty());
        assert_eq!(
            preceding.map(str::trim),
            Some("#[cfg(test)]"),
            "{definition} must remain test-only"
        );
    }
}
