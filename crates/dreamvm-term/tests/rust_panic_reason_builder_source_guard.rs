//! Source boundary for the purpose-bound owned Rust panic reason builder.

#![cfg(all(feature = "term-heap-kernel-migration", target_pointer_width = "64"))]

use std::fs;
use std::path::Path;

#[test]
fn rust_panic_reason_builder_uses_one_private_fragment_authority() {
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    let domain = fs::read_to_string(manifest.join("src/execution_word/term_domain.rs"))
        .expect("term domain source");
    let lifecycle = fs::read_to_string(manifest.join("src/execution_word/fragment_lifecycle.rs"))
        .expect("Fragment lifecycle source");
    let storage = fs::read_to_string(manifest.join("src/execution_word/region_set/storage.rs"))
        .expect("RegionSet storage source");
    let builder = domain
        .split_once("pub fn build_rust_panic_reason(")
        .and_then(|(_, suffix)| suffix.split_once("pub(super) fn seal_region_set_detach("))
        .map(|(builder, _)| builder)
        .expect("one Rust panic reason builder slice");

    for required in [
        "Atom::known(\"rust_panic\")",
        "BINARY_SYSTEM_LIMIT_BITS",
        "let inline = bit_len <= 512;",
        "BINARY_WINDOW_INLINE",
        "BINARY_WINDOW_LEASED",
        "RegionSetDetachBinaryManifestEntry::try_from_prepared_bytes(",
        "fragment_storage_seal_candidate(segments, roots)",
        ".into_detached_root(0)",
        ".into_owned()",
    ] {
        assert!(
            builder.contains(required),
            "the Rust panic reason builder must retain {required}"
        );
    }
    for forbidden in [
        "ProcessHeap",
        "RegionSetOwner",
        "OffHeapTerm",
        "BinaryOwnerLease",
        "unsafe",
    ] {
        assert!(
            !builder.contains(forbidden),
            "the Rust panic reason builder recovered forbidden authority: {forbidden}"
        );
    }
    assert_eq!(
        builder.matches("roots.push(").count(),
        1,
        "the purpose builder must declare exactly one exported tuple root"
    );
    assert_eq!(
        lifecycle
            .matches("pub(super) fn try_from_prepared_bytes(")
            .count(),
        1,
        "one lifecycle-contained prepared binary owner mint must exist"
    );
    assert!(
        storage.contains("pub(in crate::execution_word) fn into_vec(self) -> Vec<u8>"),
        "OwnedBinaryBytes must open only inside the selected execution-word kernel"
    );
}
