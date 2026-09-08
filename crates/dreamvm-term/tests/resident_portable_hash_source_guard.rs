//! Source boundary for the rooted resident portable-hash continuation.

#![cfg(all(feature = "term-heap-kernel-migration", target_pointer_width = "64"))]

use std::fs;
use std::path::PathBuf;

fn storage_source() -> String {
    fs::read_to_string(
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src/execution_word/region_set/storage.rs"),
    )
    .expect("RegionSet storage source")
}

fn portable_hash_section(source: &str) -> &str {
    let start = source
        .find("pub enum RegionSetPortableHashAlgorithm")
        .expect("the purpose-specific algorithm boundary remains present");
    let end = source[start..]
        .find("/// Owner-free logical receipt for one resident overlay candidate key.")
        .map(|offset| start + offset)
        .expect("the resident hash authority remains lexically bounded");
    &source[start..end]
}

#[test]
fn resident_hash_retains_only_inventoried_roots_and_source_free_coordinates() {
    let source = storage_source();
    let section = portable_hash_section(&source);

    for required in [
        "pub struct RegionSetPortableHashSession",
        "pub fn visit_roots_mut",
        "pub fn root_count",
        "pub fn into_source",
        "refresh_portable_hash_session_after_collection",
        "PreparedResidentMapSnapshotProgress",
        "RegionSetPortableHashProgress::NeedCapacity",
        "RegionSetPortableHashProgress::NeedResidentSemanticRoot",
        "PortableHashEvent::NativeRecordValue",
        ".finish()",
    ] {
        assert!(
            section.contains(required),
            "the resident hash boundary must retain {required}"
        );
    }

    for forbidden in [
        "take_owned_roots",
        "detach_owned_term",
        "start_fragment_root_batch_detach",
        "finish_fragment_root_batch_detach",
        "materialize_owned_term",
        "seal_region_set_detach",
        "copy_into",
        ".raw()",
        "unsafe {",
    ] {
        assert!(
            !section.contains(forbidden),
            "the resident hash boundary must not use {forbidden}"
        );
    }
}

#[test]
fn resident_hash_capacity_and_ready_paths_are_transactional() {
    let source = storage_source();
    let section = portable_hash_section(&source);
    let advance = section
        .split_once("pub fn advance_portable_hash_session(")
        .map(|(_, suffix)| suffix)
        .expect("one bounded advance function");

    assert!(advance.contains("hash.try_reserve_events(work_budget)"));
    assert!(advance.contains("session.work.push($restore);"));
    assert!(section.contains("Every capacity outcome restores the exact current task"));
    assert!(advance.contains(".take()\n                    .ok_or"));
    assert!(advance.contains("RegionSetPortableHashProgress::Ready"));
    assert!(!advance.contains("Vec::from_iter"));
    assert!(!advance.contains("collect::<"));
}
