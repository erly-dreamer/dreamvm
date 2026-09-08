//! Structural laws for selected scheduler-seed module publication.

use std::fs;
use std::path::{Path, PathBuf};

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("dreamvm-sched remains below <workspace>/crates")
        .to_path_buf()
}

fn source(path: &str) -> String {
    fs::read_to_string(workspace_root().join(path)).expect("guard source must be readable")
}

fn rust_item<'source>(source: &'source str, marker: &str) -> &'source str {
    let start = source
        .find(marker)
        .unwrap_or_else(|| panic!("missing Rust item: {marker}"));
    let body_start = source[start..]
        .find('{')
        .map(|offset| start + offset)
        .unwrap_or_else(|| panic!("missing Rust item body: {marker}"));
    let mut depth = 0usize;
    for (offset, byte) in source[body_start..].bytes().enumerate() {
        match byte {
            b'{' => depth += 1,
            b'}' => {
                depth -= 1;
                if depth == 0 {
                    return &source[start..=body_start + offset];
                }
            }
            _ => {}
        }
    }
    panic!("unterminated Rust item: {marker}")
}

#[test]
fn embedded_support_uses_the_joined_callable_and_dispatch_batch() {
    let beam = source("crates/dreamvm-sched/src/beam.rs");
    let install = rust_item(&beam, "fn install_initial_support_modules(");
    assert!(install.contains("self.activate_portable_module_batch(modules)"));
    assert_eq!(beam.matches("fn stage_module_activation_batch(").count(), 0);
    assert_eq!(beam.matches("fn stage_module_activation(").count(), 0);
    assert!(beam.contains("#[cfg(test)]\n    fn publish_module_registration_batch("));

    let selected = beam
        .split_once("/// Stage a complete selected portable batch")
        .map(|(_, selected)| selected)
        .expect("the selected batch stage remains explicit");
    let stage = rust_item(selected, "fn stage_portable_module_batch(");
    for law in [
        "try_reserve_exact(modules.len())",
        ".reserve_module_activation_batch(candidates)",
        "claim.prepare_all(self.kernel.state().term_domain_lease())",
        "rejection.into_failure_and_batch()",
        ".abort_module_activation_batch(&mut batch)",
        ".stage_activated_batch(activated.into_prepared())",
    ] {
        assert!(
            stage.contains(law),
            "missing selected batch stage law: {law}"
        );
    }

    let publish = rust_item(&beam, "pub fn activate_portable_module_batch(");
    let reserve = publish
        .find(".try_reserve_exact(modules.len())")
        .expect("the current-owner cohort reserves before staging");
    let stage = publish
        .find("self.stage_portable_module_batch(modules)")
        .expect("one owner-bearing batch stage remains");
    let callable = publish
        .find("prepare_staged_modules_for_publication(tokens)")
        .expect("callable current is prepared");
    let dispatch = publish
        .find("prepare_registration_batch(&pending, true)")
        .expect("the dispatch successor is prepared");
    let callable_commit = publish
        .find("prepared_callable.commit_and_seal()")
        .expect("callable current commits once");
    let dispatch_commit = publish
        .find("prepared_registration.commit()")
        .expect("the prepared dispatch snapshot commits once");
    assert!(reserve < stage);
    assert!(stage < callable && callable < dispatch);
    assert!(dispatch < callable_commit && callable_commit < dispatch_commit);
    assert!(publish.contains("Arc::ptr_eq(pending_owner, &current)"));
}
