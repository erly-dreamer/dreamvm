//! Structural laws for selected persistent-term ownership settlement.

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
fn request_is_rootless_while_holder_retains_only_owned_sources() {
    let interp = source("crates/dreamvm-interp/src/lib.rs");
    let request = rust_item(&interp, "pub struct ResidentPersistentTermRequest");
    for field in [
        "resume_ip",
        "owner",
        "operation",
        "destination",
        "generation",
    ] {
        assert!(request.contains(field), "request lost {field}");
    }
    for forbidden in ["ProcessWord", "OwnedTerm"] {
        assert!(!request.contains(forbidden), "request retained {forbidden}");
    }

    let holder = rust_item(&interp, "struct ResidentPersistentTermHolder");
    assert!(holder.contains("sources: [Option<dreamvm_term::OwnedTerm>; 2]"));
    assert!(holder.contains("stage: ResidentPersistentTermStage"));
}

#[test]
fn lookup_owner_and_import_recipe_survive_allocation_retry() {
    let interp = source("crates/dreamvm-interp/src/lib.rs");
    let take = rust_item(&interp, "pub fn take_persistent_term_import(");
    assert!(take.contains("ResidentPersistentTermStage::OwnedResult(Some(result))"));
    assert!(take.contains("persistent_term_existing_plan"));
    assert!(take.contains("owned.try_reserve_exact(1)"));
    let restore = rust_item(&interp, "pub fn restore_persistent_term_import(");
    assert!(restore.contains("*slot = Some(owned)"));
    assert!(restore.contains("*plan_slot = Some(plan)"));

    let kernel = source("crates/dreamvm-sched/src/process_kernel.rs");
    let settle = rust_item(
        &kernel,
        "pub(crate) fn install_running_persistent_term_settlement(",
    );
    assert!(settle.contains("prepare_guarded_owned_term_term_build"));
    assert!(settle.contains("installer.install_recoverable()"));
    assert!(settle.contains("restore_persistent_term_import"));
    assert!(settle.contains("rejection.is_allocation()"));
}

#[test]
fn scheduler_retries_the_same_request_and_erase_all_prebuilds_result() {
    let task = source("crates/dreamvm-sched/src/task.rs");
    assert!(task.contains("PersistentTerm(ResidentPersistentTermRequest)"));
    let run_loop = source("crates/dreamvm-sched/src/run_loop/mod.rs");
    assert!(run_loop.contains("InterpError::PersistentTermSettlementRequested { request }"));
    assert!(run_loop.contains("PendingResidentMaterialization::PersistentTerm(request)"));

    let interp = source("crates/dreamvm-interp/src/lib.rs");
    let runtime = rust_item(&interp, "fn try_intercept_runtime_bif(");
    let prebuild = runtime
        .find("let result = ctx.term_context?.atom_word(&ok).ok()?")
        .unwrap();
    let swap = runtime
        .find("ctx.persistent_term_table.as_ref()?.erase_all()")
        .unwrap();
    let publish = runtime
        .find("self.finish_intercept_value(result, is_tail)")
        .unwrap();
    assert!(prebuild < swap && swap < publish);

    let kernel = source("crates/dreamvm-sched/src/process_kernel.rs");
    let settle = rust_item(
        &kernel,
        "pub(crate) fn install_running_persistent_term_settlement(",
    );
    let erase_true = settle
        .find("let erase_true = if request.operation() == Operation::Erase")
        .unwrap();
    let take_sources = settle.find("take_persistent_term_point_sources").unwrap();
    let erase = settle.find("table.erase(sources.key)").unwrap();
    assert!(erase_true < take_sources && take_sources < erase);
    assert!(settle.contains("erase_true.expect"));
}
