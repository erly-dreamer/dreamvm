//! Source boundary for the inactive private B5 resource-owner precursor.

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
fn b5_resource_owner_stays_private_feature_only_and_unconsumed() {
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    let workspace = manifest
        .parent()
        .and_then(Path::parent)
        .expect("dreamvm workspace");
    let storage_path = manifest.join("src/execution_word/region_set/storage.rs");
    let storage = fs::read_to_string(&storage_path).expect("B5 storage source");
    let library = fs::read_to_string(manifest.join("src/lib.rs")).expect("term crate surface");
    let lifecycle = fs::read_to_string(manifest.join("src/execution_word/fragment_lifecycle.rs"))
        .expect("Fragment lifecycle source");
    let structural = fs::read_to_string(manifest.join("src/execution_word/structural_fragment.rs"))
        .expect("structural Fragment source");
    let planner =
        fs::read_to_string(manifest.join("src/execution_word/region_set/storage/fragment_copy.rs"))
            .expect("Fragment copy planner source");
    let production = storage
        .split("#[cfg(test)]\nmod tests")
        .next()
        .expect("B5 production prefix");

    for required in [
        "struct ResidentResourceDescriptor {",
        "struct ContainedResourceDescriptor(Option<ResidentResourceDescriptor>);",
        "ResidentResource = 0x87,",
        "MigrationTermFamily::Resource => {",
        "DescriptorRecordKind::ResidentResource => assert_send::<ResidentResourceDescriptor>()",
    ] {
        assert!(
            production.contains(required),
            "the private resource-owner boundary must retain {required}"
        );
    }
    assert!(
        production.contains(
            "B5FamilyAdmission::ResidentDescriptor(DescriptorRecordKind::ResidentResource)"
        ),
        "Resource must select the exact resident descriptor"
    );
    assert_eq!(
        production
            .matches("ContainedResourceDescriptor::new(")
            .count(),
        1,
        "stopped relocation has the sole production preparation constructor"
    );
    assert_eq!(
        production
            .matches("let record = record.into_inner();")
            .count(),
        1,
        "the contained input escapes only at the checked raw-write tail"
    );
    assert_eq!(
        production
            .matches(".cast::<ResidentResourceDescriptor>()")
            .count(),
        5,
        "validation, projection, relocation, write, and retirement share one concrete record"
    );

    for forbidden in [
        "pub struct ResidentResourceDescriptor",
        "pub enum ResidentResourceDescriptor",
        "pub struct ContainedResourceDescriptor",
        "pub use execution_word::region_set::storage::ResidentResourceDescriptor",
        "force_close",
        ".resource.close(",
        "ExternalManifest",
        "FragmentObjectShape::Resource",
        "Term::Resource",
    ] {
        assert!(
            !production.contains(forbidden),
            "the inactive resource owner must not gain {forbidden} authority"
        );
    }
    for symbol in ["ResidentResourceDescriptor", "ContainedResourceDescriptor"] {
        assert!(
            !library.contains(symbol),
            "private resource symbol {symbol} must not be re-exported"
        );
    }
    for (name, source) in [
        ("Fragment lifecycle", lifecycle.as_str()),
        ("Fragment planner", planner.as_str()),
    ] {
        for forbidden in [
            "ExternalLeaseKind::Resource",
            "ResourceRef",
            "ResidentResourceDescriptor",
            "ContainedResourceDescriptor",
        ] {
            assert!(
                !source.contains(forbidden),
                "{name} must not consume the inactive Resource carrier: {forbidden}"
            );
        }
    }
    for forbidden in [
        "FragmentObjectShape::Resource",
        "resource_projection(",
        "ResourceRef",
    ] {
        assert!(
            !structural.contains(forbidden),
            "structural Fragment must keep Resource closed: {forbidden}"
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
        if source_path == storage_path {
            continue;
        }
        let source = fs::read_to_string(&source_path).expect("Rust source");
        for forbidden in ["ResidentResourceDescriptor", "ContainedResourceDescriptor"] {
            assert!(
                !source.contains(forbidden),
                "resource-owner authority {forbidden} escaped into {}",
                source_path.display()
            );
        }
    }
}
