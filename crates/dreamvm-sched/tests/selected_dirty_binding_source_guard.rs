//! Source guard for selected Rustler dirty-binding containment.
//!
//! The selected term-heap kernel rejects legacy dirty BIF registrations, so
//! scheduler construction must not retain adapters or binding calls for that
//! absent provider. Default construction keeps the complete dirty-worker
//! query and effect authority.

const SELECTED_EXCLUSION: &str = "#[cfg(not(feature = \"term-heap-kernel-migration\"))]";

fn assert_selected_hidden(source: &str, declaration: &str) {
    let offset = source
        .find(declaration)
        .unwrap_or_else(|| panic!("dirty binding declaration exists: {declaration}"));
    let preceding = source[..offset]
        .lines()
        .rev()
        .find(|line| !line.trim().is_empty())
        .map(str::trim);
    assert_eq!(
        preceding,
        Some(SELECTED_EXCLUSION),
        "selected scheduler still exposes: {declaration}"
    );
}

#[test]
fn selected_scheduler_excludes_the_complete_dirty_binding_cohort() {
    let source = include_str!("../src/beam.rs");

    for declaration in [
        "struct SchedulerRustlerDirtyProcessQueries",
        "impl SchedulerRustlerDirtyProcessQueries",
        "struct SchedulerRustlerDirtyProcessEffects",
        "impl dreamvm_bif_erlang::dirty_rustler_vm::RustlerDirtyProcessEffects",
        "bif_table.bind_rustler_dirty_vm(",
        "bif_table.bind_rustler_dirty_process_queries(",
        "bif_table.bind_rustler_dirty_process_effects(",
    ] {
        assert_selected_hidden(source, declaration);
    }
}

#[test]
fn dirty_binding_methods_remain_default_only_at_the_provider() {
    let source = include_str!("../../dreamvm-bif-erlang/src/dispatch.rs");

    for declaration in [
        "pub fn bind_rustler_dirty_vm(",
        "pub fn bind_rustler_dirty_process_queries(",
        "pub fn bind_rustler_dirty_process_effects(",
    ] {
        assert_selected_hidden(source, declaration);
    }
}
