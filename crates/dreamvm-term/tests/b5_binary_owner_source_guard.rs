//! Source boundary for the inactive private B5 binary-owner precursor.

#![cfg(all(feature = "term-heap-kernel-migration", target_pointer_width = "64"))]

use std::fs;
use std::path::{Path, PathBuf};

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
fn b5_binary_owner_stays_private_feature_only_and_unconsumed() {
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    let workspace = manifest
        .parent()
        .and_then(Path::parent)
        .expect("dreamvm workspace");
    let binary_storage =
        fs::read_to_string(manifest.join("src/binary_storage.rs")).expect("binary storage source");
    let storage = fs::read_to_string(manifest.join("src/execution_word/region_set/storage.rs"))
        .expect("B5 storage source");
    let library = fs::read_to_string(manifest.join("src/lib.rs")).expect("term crate surface");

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
        "only the resident B5 descriptor mints the owner"
    );
    assert_eq!(
        storage.matches(".owner.clone_exact()").count(),
        1,
        "only stopped B5 relocation clones a captured owner"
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
