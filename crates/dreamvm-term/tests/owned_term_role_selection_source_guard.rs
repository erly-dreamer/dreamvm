//! Source guard for the opaque same-backing owned-role selector.

use std::fs;
use std::path::PathBuf;

fn crate_source(path: &str) -> String {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    fs::read_to_string(root.join(path)).expect("guard source must remain readable")
}

#[test]
fn role_path_is_semantic_and_exposes_no_storage_locus() {
    let source = crate_source("src/execution_word/owned_term_visit.rs");
    let start = source
        .find("pub struct OwnedTermRolePath")
        .expect("the opaque role path must remain present");
    let end = source[start..]
        .find("enum PortableNode")
        .map(|offset| start + offset)
        .expect("the carrier section must remain bounded");
    let carriers = &source[start..end];

    assert!(carriers.contains("steps: Box<[OwnedTermRolePathStep]>"));
    for forbidden in [
        "pub steps:",
        "ExecutionWord",
        "FragmentRootLocation",
        "ResolvedFragmentRoot",
        "RootId",
        "SharedFragmentRoot",
    ] {
        assert!(
            !carriers.contains(forbidden),
            "role carriers must not expose {forbidden}"
        );
    }
}

#[test]
fn selection_consumes_exact_source_and_recovers_it_on_rejection() {
    let source = crate_source("src/execution_word/owned_term_visit.rs");
    assert!(source.contains("pub fn select_same_backing_roles(\n        self,"));
    assert!(source.contains("pub source: OwnedTerm"));
    assert!(source.contains("pub paths: Box<[OwnedTermRolePath]>"));
    assert!(source.contains("OwnedTermRoleSelectionRejection::CrossBacking"));
    assert!(!source.contains("pub fn select_same_backing_roles(\n        &self,"));
}

#[test]
fn internal_child_selector_preserves_shared_root_density() {
    let lifecycle = crate_source("src/execution_word/fragment_lifecycle.rs");
    let persistent = crate_source("src/execution_word/persistent_map.rs");
    assert!(lifecycle.contains("fn select_internal_root("));
    assert!(lifecycle.contains("root.selector = location.same_backing_selector();"));
    assert!(persistent.contains("size_of::<SharedFragmentRoot>() == 32"));
    assert!(!lifecycle.contains("pub fn select_internal_root("));
}
