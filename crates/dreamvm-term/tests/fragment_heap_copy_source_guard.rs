//! Source boundary for the inactive private Fragment-to-B5 transaction.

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
fn fragment_heap_copy_stays_private_safe_and_unconsumed() {
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    let workspace = manifest
        .parent()
        .and_then(Path::parent)
        .expect("dreamvm workspace");
    let storage = fs::read_to_string(manifest.join("src/execution_word/region_set/storage.rs"))
        .expect("B5 storage source");
    let planner =
        fs::read_to_string(manifest.join("src/execution_word/region_set/storage/fragment_copy.rs"))
            .expect("Fragment copy planner source");
    let lifecycle = fs::read_to_string(manifest.join("src/execution_word/fragment_lifecycle.rs"))
        .expect("Fragment lifecycle source");

    for forbidden in [
        "unsafe",
        "OffHeapTerm",
        "Compact",
        "UniqueAttachmentCandidate",
        "AttachedUnique",
        "FragmentAttachmentDestinationClaim",
        "PublicationTargetClaim",
        "RegionAttachment",
        "AttachmentGeneration",
        "Claim",
        "Witness",
        "Guard",
        "pub fn",
        "pub struct",
        "pub enum",
    ] {
        assert!(
            !planner.contains(forbidden),
            "the safe child planner must not contain {forbidden}"
        );
    }
    for owning_term in ["Term::", "<Term>", " Term,", " Term)", " Term {"] {
        assert!(
            !planner.contains(owning_term),
            "the child planner must not convert owning Term storage"
        );
    }

    let install = storage
        .split("fn prepare_fragment_heap_copy_transit")
        .nth(1)
        .and_then(|suffix| suffix.split("pub(super) fn build_empty").next())
        .expect("one lexical Fragment install cohort");
    for forbidden in [
        "UniqueAttachmentCandidate",
        "AttachedUnique",
        "FragmentAttachmentDestinationClaim",
        "PublicationTargetClaim",
        "RegionAttachment",
        "AttachmentGeneration",
        "OffHeapTerm",
    ] {
        assert!(
            !install.contains(forbidden),
            "the 5b install must not borrow historical authority {forbidden}"
        );
    }
    for owning_term in ["Term::", "<Term>", " Term,", " Term)", " Term {"] {
        assert!(
            !install.contains(owning_term),
            "the 5b install must not convert owning Term storage"
        );
    }
    assert_eq!(
        storage
            .matches("fn prepare_fragment_heap_copy_transit")
            .count(),
        1,
        "one private transit preparation entry"
    );
    assert_eq!(
        storage.matches("fn install_fragment_copy_inner").count(),
        1,
        "one private install transaction"
    );
    assert_eq!(
        storage.matches(".commit_stopped_replacement(").count(),
        3,
        "growth, collection, and Fragment copy share the sole physical commit"
    );
    assert_eq!(
        storage.matches("fn commit_stopped_replacement(").count(),
        1,
        "one physical replacement implementation remains"
    );

    for type_name in ["FragmentHeapCopyTransit", "FragmentHeapCopySource"] {
        assert!(lifecycle.contains(&format!("pub(super) struct {type_name}")));
        assert!(!lifecycle.contains(&format!("impl Clone for {type_name}")));
        assert!(!lifecycle.contains(&format!("impl Copy for {type_name}")));
    }
    assert!(
        lifecycle.contains("assert_send::<FragmentHeapCopyTransit>();"),
        "the inert transit remains movable to a same-VM receiver"
    );

    let mut sources = Vec::new();
    for entry in fs::read_dir(workspace.join("crates")).expect("workspace crates") {
        let crate_root = entry.expect("crate entry").path();
        let source_root = crate_root.join("src");
        if source_root.is_dir() {
            rust_sources(&source_root, &mut sources);
        }
    }
    for source_path in sources {
        let source = fs::read_to_string(&source_path).expect("Rust source");
        if source_path == manifest.join("src/execution_word/region_set/storage.rs") {
            continue;
        }
        for symbol in [
            ".prepare_fragment_heap_copy_transit(",
            ".install_fragment_copy(",
            ".install_fragment_copy_with_fault(",
        ] {
            assert!(
                !source.contains(symbol),
                "inactive Fragment install consumer escaped into {}",
                source_path.display()
            );
        }
    }
}
