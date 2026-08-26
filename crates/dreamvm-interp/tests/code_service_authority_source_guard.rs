//! Structural guard for scheduler-owned code mutation authority.

use std::fs;
use std::path::Path;

#[test]
fn interpreter_has_no_synchronous_module_mutation_path() {
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    let source = fs::read_to_string(manifest.join("src/lib.rs")).expect("interpreter source");
    let production = source
        .split_once("mod tests {")
        .expect("interpreter unit tests remain in one trailing module")
        .0;
    let runtime = fs::read_to_string(manifest.join("src/dispatch/runtime_code_loading.rs"))
        .expect("runtime code-loading source");

    for forbidden in [
        "fn inline_load_module(",
        ".ensure_loaded(",
        ".load_module(",
        ".lookup_current(",
        ".admit_current_module(",
        ".delete_current(",
        ".stick_module(",
        ".unstick_module(",
        ".add_patha(",
        ".add_pathz(",
        ".add_paths(",
        ".replace_path(",
        ".del_path(",
        ".set_path(",
        "entry.curr",
        "load_preloaded_module_transient",
        "prepare_resolved_module(",
    ] {
        assert!(
            !production.contains(forbidden) && !runtime.contains(forbidden),
            "interpreter production code must not recover code mutation authority: {forbidden}"
        );
    }

    assert!(
        !source.contains(".load_module("),
        "interpreter unit tests must activate modules through TestCodeActivation"
    );
    assert!(production.contains(".current_module("));
    assert!(production.contains(".acquire_current_for_dispatch("));
    assert!(runtime.contains(".current_module("));
    assert!(runtime.contains(".acquire_current_for_dispatch("));
    assert!(runtime.contains("RuntimeBifResult::ModuleNotLoaded"));
}

#[test]
fn valid_code_mutations_submit_and_dynamic_misses_escape() {
    let source = fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("src/lib.rs"))
        .expect("interpreter source");
    let funnel = source
        .split_once("fn try_intercept_code(")
        .expect("code intercept funnel remains present")
        .1
        .split_once("fn normalized_code_service_operation(")
        .expect("normalization remains adjacent to the funnel")
        .0;
    assert!(funnel.contains("service.submit(caller, operation)"));
    assert!(funnel.contains("service.submit_load_binary("));

    let normalized = source
        .split_once("fn normalized_code_service_operation(")
        .expect("code operation normalization remains present")
        .1
        .split_once("fn try_intercept_file(")
        .expect("normalization remains bounded before the next intercept")
        .0;
    for operation in [
        "CodeServiceOperation::EnsureLoaded(",
        "CodeServiceOperation::EnsureModulesLoaded(",
        "CodeServiceOperation::LoadFile(",
        "CodeServiceOperation::LoadAbs {",
        "CodeServiceOperation::LoadBinary {",
        "CodeServiceOperation::AtomicLoad(",
        "CodeServiceOperation::StickDir {",
        "CodeServiceOperation::StickModule {",
        "CodeServiceOperation::AddPath {",
        "CodeServiceOperation::AddPaths {",
        "CodeServiceOperation::ReplacePath {",
        "CodeServiceOperation::DelPath(",
        "CodeServiceOperation::SetPath(",
        "CodeServiceOperation::Delete {",
    ] {
        assert!(
            normalized.contains(operation),
            "missing normalized {operation}"
        );
    }
    assert!(funnel.contains("raw: true"));

    assert!(source.contains("Err(InterpError::ModuleNotLoaded {"));
    assert!(source.contains("self.save_dispatch_module();"));
}

#[test]
fn scheduler_code_service_owns_each_normalized_mutation() {
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    let scheduler = fs::read_to_string(
        manifest
            .parent()
            .expect("workspace crates directory")
            .join("dreamvm-sched/src/code_service.rs"),
    )
    .expect("scheduler code-service source");

    for operation in [
        "PreparedCodeOperation::StickModule",
        "PreparedCodeOperation::AddPaths",
        "PreparedCodeOperation::DelPath",
        "PreparedCodeOperation::SetPath",
        "PreparedCodeOperation::Delete",
    ] {
        assert!(
            scheduler.contains(operation),
            "scheduler is missing serialized apply ownership for {operation}"
        );
    }
    assert!(scheduler.contains("PendingActivation::StickModule"));
}
