//! Source boundary for the inactive private B5 binary-owner precursor.

#![cfg(all(feature = "term-heap-kernel-migration", target_pointer_width = "64"))]

use std::fs;
use std::path::{Path, PathBuf};

#[allow(dead_code)]
#[path = "support/rust_source.rs"]
mod rust_source;

fn rust_sources(root: &Path, output: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(root).expect("source directory") {
        let path = entry.expect("source entry").path();
        if path.is_dir() {
            rust_sources(&path, output);
        } else if path.extension().is_some_and(|extension| extension == "rs") {
            output.push(path);
        }
    }
}

#[test]
fn b5_binary_owner_stays_private_feature_only_and_narrowly_consumed() {
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    let workspace = manifest
        .parent()
        .and_then(Path::parent)
        .expect("dreamvm workspace");
    let binary_storage =
        fs::read_to_string(manifest.join("src/binary_storage.rs")).expect("binary storage source");
    let storage = fs::read_to_string(manifest.join("src/execution_word/region_set/storage.rs"))
        .expect("B5 storage source");
    let storage_production = rust_source::production_code(&storage);
    let binary_match_range_evidence =
        manifest.join("src/execution_word/region_set/storage/binary_match_range_evidence.rs");
    assert!(
        storage.contains(
            "#[cfg(test)]\n#[path = \"storage/binary_match_range_evidence.rs\"]\nmod binary_match_range_evidence;"
        ),
        "binary-match range evidence must remain reachable only through the test configuration"
    );
    assert!(
        !storage_production.contains("binary_match_range_evidence"),
        "binary-match range evidence must stay absent from production B5 storage"
    );
    let planner =
        fs::read_to_string(manifest.join("src/execution_word/region_set/storage/fragment_copy.rs"))
            .expect("Fragment copy planner source");
    let lifecycle = fs::read_to_string(manifest.join("src/execution_word/fragment_lifecycle.rs"))
        .expect("Fragment lifecycle source");
    let library = fs::read_to_string(manifest.join("src/lib.rs")).expect("term crate surface");
    let scoped_projection = storage
        .split_once("pub fn with_binary_bytes<R>(")
        .expect("scoped binary projection start")
        .1
        .split_once("/// Copy one whole-byte resident binary into host-owned bytes.")
        .expect("scoped binary projection end")
        .0;

    for required in [
        "for<'bytes> FnOnce(&'bytes [u8]) -> R",
        "pub fn with_binary_window<R>(",
        "let mut inline = [0_u8; 64];",
        ".accessible_bytes()",
    ] {
        assert!(
            scoped_projection.contains(required),
            "scoped binary projection must retain {required}"
        );
    }
    for forbidden in [
        "BinaryOwnerLease",
        "clone_exact",
        "into_fragment_source_storage",
        "pub fn binary_owner",
        "unsafe",
    ] {
        assert!(
            !scoped_projection.contains(forbidden),
            "scoped bytes recovered binary-owner authority: {forbidden}"
        );
    }

    for symbol in [
        "pub(crate) struct BinaryOwnerLease",
        "pub(crate) enum BinaryOwnerLeaseRejection",
        "pub(crate) struct BinaryOwnerLeaseFailure",
        "PinnedWritable",
    ] {
        assert!(
            binary_storage.contains(symbol),
            "the private binary-owner vocabulary must retain {symbol}"
        );
    }
    assert_eq!(
        binary_storage
            .matches("pub(crate) fn try_from_storage(")
            .count(),
        1,
        "one consuming owner mint remains"
    );
    assert_eq!(
        binary_storage.matches("pub(crate) fn clone_exact(").count(),
        1,
        "one exact relocation clone remains"
    );
    assert_eq!(
        storage
            .matches("BinaryOwnerLease::try_from_storage(")
            .count(),
        1,
        "the resident B5 descriptor keeps its sole storage mint"
    );
    assert_eq!(
        lifecycle
            .matches("BinaryOwnerLease::try_from_storage(")
            .count(),
        2,
        "the module-literal manifest and proof-only Fragment source have exact consuming captures"
    );
    assert_eq!(
        lifecycle
            .matches("Some(Self::binary(self.binary_owner()?.clone_exact()))")
            .count(),
        1,
        "one source group clone enters each manifest entry"
    );
    assert_eq!(
        binary_storage
            .matches("pub(crate) fn into_fragment_source_storage(")
            .count(),
        1,
        "proof capture can recover storage only on generation failure"
    );
    for (purpose, marker) in [
        ("binary-match source", "pub fn prepare_binary_match_source("),
        ("binary-match result", "fn stage_binary_match_range("),
        (
            "recoverable term build",
            "fn try_duplicate_for_recoverable_preparation(",
        ),
        ("stopped relocation", "fn initialize_relocated_descriptors("),
    ] {
        let owner = rust_source::item(&storage_production, marker);
        assert_eq!(
            owner.matches(".owner.clone_exact()").count(),
            1,
            "{purpose} owns one exact binary-owner clone"
        );
    }
    assert_eq!(
        planner.matches("owner.clone_exact()").count(),
        1,
        "one validated Fragment binary locus reacquires a B5 owner"
    );
    assert_eq!(
        lifecycle
            .matches("self.binary_owner()?.clone_exact()")
            .count(),
        1,
        "the contained binary-owner wrapper is the sole lifecycle binary clone caller"
    );
    assert_eq!(
        planner.matches(".clone_exact()").count(),
        1,
        "the Fragment planner has one validated owner clone caller"
    );
    let binary_storage_production = binary_storage
        .split("#[cfg(all(test, feature = \"term-heap-kernel-migration\"))]")
        .next()
        .expect("binary-storage production prefix");
    assert_eq!(
        binary_storage_production.matches(".clone_exact()").count(),
        0,
        "binary storage defines but does not consume its owner clone in production"
    );
    assert_eq!(
        binary_storage
            .matches("RetainedBinaryRoot::PinnedWritable {")
            .count(),
        1,
        "only Writable repack mints frozen pinned-root metadata"
    );
    for forbidden in [
        "pub struct BinaryOwnerLease",
        "pub enum BinaryOwnerLeaseRejection",
        "pub use binary_storage::BinaryOwnerLease",
        "FragmentHeapCopy",
        "ExternalManifest",
        "ProcessHeap",
        "OffHeapTerm",
    ] {
        assert!(
            !binary_storage.contains(forbidden),
            "binary owner storage must not gain {forbidden} authority"
        );
    }
    for forbidden in ["BinaryOwnerLease", "PinnedWritable"] {
        assert!(
            !library.contains(forbidden),
            "private binary owner symbol {forbidden} must not be re-exported"
        );
    }

    let mut sources = Vec::new();
    for entry in fs::read_dir(workspace.join("crates")).expect("workspace crates") {
        let source_root = entry.expect("crate entry").path().join("src");
        if source_root.is_dir() {
            rust_sources(&source_root, &mut sources);
        }
    }
    for source_path in sources {
        if source_path == manifest.join("src/binary_storage.rs")
            || source_path == manifest.join("src/execution_word/region_set/storage.rs")
            || source_path == manifest.join("src/execution_word/fragment_lifecycle.rs")
            || source_path
                == manifest.join("src/execution_word/region_set/storage/fragment_copy.rs")
            || source_path == binary_match_range_evidence
        {
            continue;
        }
        let source = fs::read_to_string(&source_path).expect("Rust source");
        for forbidden in [
            "BinaryOwnerLease",
            "BinaryOwnerLeaseRejection",
            "PinnedWritable",
        ] {
            assert!(
                !source.contains(forbidden),
                "binary-owner authority {forbidden} escaped into {}",
                source_path.display()
            );
        }
    }
}
