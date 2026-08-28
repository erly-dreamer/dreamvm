//! Source boundary for the private selected B5 resource-owner paths.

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
fn b5_resource_owner_stays_private_and_has_only_selected_consumers() {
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
    let term_builder_resource = production
        .split("pub fn resource(")
        .nth(1)
        .and_then(|suffix| suffix.split("/// Stage one typed process identity").next())
        .expect("the selected TermBuilder Resource constructor");
    assert_eq!(
        term_builder_resource
            .matches("ContainedResourceDescriptor::new(resource)")
            .count(),
        1,
        "TermBuilder must contain its exact ResourceRef before plan storage"
    );
    assert!(!term_builder_resource.contains("resource.clone()"));
    assert!(!term_builder_resource.contains(".close("));

    let relocation = production
        .split("fn initialize_relocated_descriptors(")
        .nth(1)
        .and_then(|suffix| {
            suffix
                .split("fn initialize_relocated_descriptor_slot(")
                .next()
        })
        .expect("the stopped relocation descriptor initializer");
    let relocated_resource = relocation
        .split("DescriptorRecordKind::ResidentResource => {")
        .nth(1)
        .and_then(|suffix| {
            suffix
                .split("DescriptorRecordKind::ResidentPid => {")
                .next()
        })
        .expect("the stopped relocation Resource arm");
    assert_eq!(
        relocated_resource
            .matches("ContainedResourceDescriptor::new(")
            .count(),
        1,
        "stopped relocation must contain one clone of the exact resident ResourceRef"
    );
    assert!(relocated_resource.contains("source_descriptor.resource.clone()"));
    assert!(relocated_resource.contains("without invoking close"));
    assert!(!relocated_resource.contains(".close("));

    assert_eq!(
        production
            .matches("ContainedResourceDescriptor::new(")
            .count(),
        2,
        "only TermBuilder admission and stopped relocation may construct contained Resource input"
    );
    assert_eq!(
        planner
            .matches("ContainedResourceDescriptor::new(owner.clone())")
            .count(),
        1,
        "one joined Fragment Resource locus prepares the B5 descriptor"
    );
    assert!(!planner.contains(".close("));
    let resource_write_arm = production
        .split("ResidentDescriptorInput::Resource(record) => {")
        .nth(1)
        .and_then(|suffix| suffix.split("\n        }").next())
        .expect("one resident Resource raw-write arm");
    assert_eq!(
        resource_write_arm
            .matches("let record = record.into_inner();")
            .count(),
        1,
        "the contained input escapes only at the checked raw-write tail"
    );
    assert_eq!(
        production
            .matches(".cast::<ResidentResourceDescriptor>()")
            .count(),
        6,
        "validation, projection, relocation, selected detachment, write, and retirement share one concrete record"
    );

    for forbidden in [
        "pub struct ResidentResourceDescriptor",
        "pub enum ResidentResourceDescriptor",
        "pub struct ContainedResourceDescriptor",
        "pub use execution_word::region_set::storage::ResidentResourceDescriptor",
        "force_close",
        ".resource.close(",
        "ExternalManifest",
        "Term::Resource",
    ] {
        assert!(
            !production.contains(forbidden),
            "the selected private resource owner must not gain {forbidden} authority"
        );
    }
    assert_eq!(
        production
            .matches("shape: FragmentObjectShape::Resource,")
            .count(),
        1,
        "selected detachment has one purpose-specific Resource shape plan"
    );
    assert_eq!(
        production
            .matches("(FragmentObjectShape::Resource, DescriptorRecordKind::ResidentResource) =>")
            .count(),
        1,
        "selected detachment writes one purpose-specific Resource Fragment record"
    );
    for symbol in ["ResidentResourceDescriptor", "ContainedResourceDescriptor"] {
        assert!(
            !library.contains(symbol),
            "private resource symbol {symbol} must not be re-exported"
        );
    }
    for required in [
        "FragmentLeaseOwner::Resource(",
        "pub(super) fn begin_resource_source(",
        "pub(super) fn acquire_resource(",
        "fn joined_resource_projection(",
    ] {
        assert!(
            lifecycle.contains(required),
            "the private Fragment Resource carrier must retain {required}"
        );
    }
    for required in [
        "FragmentObjectShape::Resource",
        "pub(super) fn resource_projection(",
    ] {
        assert!(
            structural.contains(required),
            "the structural Resource shell must retain {required}"
        );
    }
    assert_eq!(
        planner
            .matches(".joined_resource_projection(frame.root)")
            .count(),
        1,
        "one planner locus consumes the proven Resource join"
    );
    assert!(!planner.contains(".resource_projection("));

    let mut sources = Vec::new();
    for entry in fs::read_dir(workspace.join("crates")).expect("workspace crates") {
        let source_root = entry.expect("crate entry").path().join("src");
        if source_root.is_dir() {
            rust_sources(&source_root, &mut sources);
        }
    }
    for source_path in sources {
        if source_path == storage_path
            || source_path
                == manifest.join("src/execution_word/region_set/storage/fragment_copy.rs")
        {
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
