//! Source boundary for the inactive private B5 MagicRef-owner precursor.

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
fn b5_magic_ref_owner_stays_private_feature_only_and_unconsumed() {
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    let workspace = manifest
        .parent()
        .and_then(Path::parent)
        .expect("dreamvm workspace");
    let storage_path = manifest.join("src/execution_word/region_set/storage.rs");
    let storage = fs::read_to_string(&storage_path).expect("B5 storage source");
    let production = storage
        .split("#[cfg(test)]\nmod tests")
        .next()
        .expect("B5 production prefix");
    let library = fs::read_to_string(manifest.join("src/lib.rs")).expect("term crate surface");
    let lifecycle = fs::read_to_string(manifest.join("src/execution_word/fragment_lifecycle.rs"))
        .expect("Fragment lifecycle source");
    let structural = fs::read_to_string(manifest.join("src/execution_word/structural_fragment.rs"))
        .expect("structural Fragment source");
    let planner =
        fs::read_to_string(manifest.join("src/execution_word/region_set/storage/fragment_copy.rs"))
            .expect("Fragment copy planner source");
    let persistent =
        fs::read_to_string(manifest.join("src/execution_word/persistent_map_store.rs"))
            .expect("persistent-map store source");
    let transfer = fs::read_to_string(manifest.join("src/transfer.rs")).expect("transfer source");

    for required in [
        "struct ResidentMagicRefDescriptor {",
        "struct ContainedMagicRefDescriptor(Option<ResidentMagicRefDescriptor>);",
        "ResidentMagicRef = 0x84,",
        "MigrationTermFamily::MagicRef => {",
        "DescriptorRecordKind::ResidentMagicRef => assert_send::<ResidentMagicRefDescriptor>()",
    ] {
        assert!(
            production.contains(required),
            "the private MagicRef-owner boundary must retain {required}"
        );
    }
    assert!(
        production.contains(
            "B5FamilyAdmission::ResidentDescriptor(DescriptorRecordKind::ResidentMagicRef)"
        )
    );
    assert_eq!(
        production
            .matches("ContainedMagicRefDescriptor::new(")
            .count(),
        1,
        "stopped relocation has the sole production preparation constructor"
    );
    assert_eq!(
        production
            .matches(
                "ResidentDescriptorInput::MagicRef(record) => {\n            let record = record.into_inner();"
            )
            .count(),
        1,
        "the contained MagicRef input escapes only at the checked raw-write tail"
    );
    assert_eq!(
        production
            .matches(".cast::<ResidentMagicRefDescriptor>()")
            .count(),
        7,
        "projection, trace, relocation, write, and retirement share one record"
    );
    for forbidden in [
        ".save_reference(",
        "recover_magic_reference(",
        ".same_shell(",
        "pub struct ResidentMagicRefDescriptor",
        "pub struct ContainedMagicRefDescriptor",
        "ExternalManifest",
        "FragmentObjectShape::MagicRef",
        "Term::MagicRef",
    ] {
        assert!(
            !production.contains(forbidden),
            "the inactive MagicRef owner must not gain {forbidden} authority"
        );
    }
    for symbol in ["ResidentMagicRefDescriptor", "ContainedMagicRefDescriptor"] {
        assert!(!library.contains(symbol), "private symbol {symbol} escaped");
        assert!(!lifecycle.contains(symbol));
        assert!(!structural.contains(symbol));
        assert!(!planner.contains(symbol));
    }
    assert!(!planner.contains("joined_magic"));
    assert!(!planner.contains("magic_reference"));
    assert!(structural.contains("ObjectKind::MagicRef\n        | ObjectKind::Fun"));
    assert!(
        lifecycle
            .contains("return Err(UniqueFragmentTransferRejection::NonEmptyManifestUnsupported);")
    );
    assert!(persistent.contains(
        "PersistentMapTermFamily::MagicRef => {\n            PersistentMapFamilyAdmission::Rejected(PersistentMapDeferredFamily::MagicManifest)"
    ));
    assert_eq!(
        transfer
            .matches(".save_reference(&prepared.reference)")
            .count(),
        1,
        "only cross-VM transfer publishes the optional weak recovery hook"
    );

    let mut sources = Vec::new();
    for entry in fs::read_dir(workspace.join("crates")).expect("workspace crates") {
        let source_root = entry.expect("crate entry").path().join("src");
        if source_root.is_dir() {
            rust_sources(&source_root, &mut sources);
        }
    }
    for source_path in sources {
        if source_path == storage_path {
            continue;
        }
        let source = fs::read_to_string(&source_path).expect("Rust source");
        for symbol in ["ResidentMagicRefDescriptor", "ContainedMagicRefDescriptor"] {
            assert!(
                !source.contains(symbol),
                "MagicRef-owner authority {symbol} escaped into {}",
                source_path.display()
            );
        }
    }
}
