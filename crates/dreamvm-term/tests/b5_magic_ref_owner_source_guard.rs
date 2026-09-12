//! Source boundary for the private B5 MagicRef owner and Fragment consumer.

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
fn b5_magic_ref_owner_stays_private_and_narrowly_consumed() {
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    let workspace = manifest
        .parent()
        .and_then(Path::parent)
        .expect("dreamvm workspace");
    let storage_path = manifest.join("src/execution_word/region_set/storage.rs");
    let storage = fs::read_to_string(&storage_path).expect("B5 storage source");
    let production = rust_source::production_code(&storage);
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
    let persistent_production = persistent
        .split("#[cfg(test)]\nmod tests")
        .next()
        .expect("persistent-map production prefix");
    let persistent_roots =
        fs::read_to_string(manifest.join("src/execution_word/persistent_map.rs"))
            .expect("persistent-root source");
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
    for (purpose, marker) in [
        ("term build", "pub fn magic_reference("),
        (
            "recoverable term build",
            "fn try_duplicate_for_recoverable_preparation(",
        ),
        ("stopped relocation", "fn initialize_relocated_descriptors("),
    ] {
        let owner = rust_source::item(&production, marker);
        assert_eq!(
            owner.matches("ContainedMagicRefDescriptor::new(").count(),
            1,
            "{purpose} owns one contained MagicRef preparation"
        );
    }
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
        9,
        "projection, trace, relocation, selected detachment, write, and retirement share one record"
    );
    for forbidden in [
        ".save_reference(",
        "recover_magic_reference(",
        ".same_shell(",
        "pub struct ResidentMagicRefDescriptor",
        "pub struct ContainedMagicRefDescriptor",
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
    }
    assert!(!planner.contains("ResidentMagicRefDescriptor"));
    assert_eq!(
        planner.matches("ContainedMagicRefDescriptor::new(").count(),
        1,
        "the Fragment planner has the sole non-relocation contained preparation"
    );
    assert_eq!(
        lifecycle.matches("struct FragmentMagicOwner {").count(),
        1,
        "the private Fragment manifest has one full-shell MagicRef owner"
    );
    assert!(structural.contains("FragmentObjectShape::MagicRef"));
    assert_eq!(
        planner
            .matches(".joined_magic_projection(frame.root)")
            .count(),
        1,
        "the private Fragment planner joins each MagicRef locus once"
    );
    assert!(!planner.contains("magic_reference"));
    assert!(
        !lifecycle.contains("into_transit("),
        "the MagicRef manifest has no attachment transfer path to guard"
    );
    assert!(persistent_production.contains(
        "PersistentMapTermFamily::Ref\n        | PersistentMapTermFamily::MagicRef\n        | PersistentMapTermFamily::Port\n        | PersistentMapTermFamily::Pid => PersistentMapFamilyAdmission::FragmentScalar"
    ));
    assert!(!persistent_production.contains("MagicManifest"));
    assert_eq!(
        lifecycle.matches("fn joined_local_magic_identity(").count(),
        3,
        "one manifest join plus shared-root and heap-copy forwarding seams admit local Magic identity"
    );
    assert_eq!(
        persistent_roots
            .matches("fn joined_local_magic_identity(")
            .count(),
        2,
        "the root and operation edge forward restricted local Magic identity"
    );
    assert_eq!(
        persistent_production
            .matches(".joined_local_magic_identity(resolved)")
            .count(),
        3,
        "the Store adapters and unified prepared source consume local Magic identity"
    );
    for forbidden in [
        "JoinedFragmentMagicProjection",
        ".joined_magic_projection(",
        "MagicPayload",
        ".save_reference(",
        "recover_magic_reference(",
        "joined_magic_owner(",
    ] {
        assert!(
            !persistent_production.contains(forbidden),
            "persistent Store must not acquire full Magic authority through {forbidden}"
        );
    }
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
    let planner_path = manifest.join("src/execution_word/region_set/storage/fragment_copy.rs");
    for source_path in sources {
        if source_path == storage_path {
            continue;
        }
        let source = fs::read_to_string(&source_path).expect("Rust source");
        assert!(
            !source.contains("ResidentMagicRefDescriptor"),
            "MagicRef-owner authority ResidentMagicRefDescriptor escaped into {}",
            source_path.display()
        );
        if source_path != planner_path {
            assert!(
                !source.contains("ContainedMagicRefDescriptor"),
                "contained MagicRef preparation escaped into {}",
                source_path.display()
            );
        }
    }
}
