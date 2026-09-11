//! Structural guards for interpreter executable-code ownership.

use std::fs;
use std::path::Path;

#[path = "support/rust_source.rs"]
mod rust_source;

use rust_source::{has_immediate_prefix, item as rust_item, ordered};

fn lexical_section<'a>(source: &'a str, start: &str, end: &str) -> &'a str {
    source
        .split_once(start)
        .unwrap_or_else(|| panic!("missing section start: {start}"))
        .1
        .split_once(end)
        .unwrap_or_else(|| panic!("missing section end: {end}"))
        .0
}

fn interpreter_production_source() -> String {
    let source = fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("src/lib.rs"))
        .expect("interpreter source");
    source
        .split_once("mod tests {")
        .expect("interpreter unit tests remain in one trailing module")
        .0
        .to_owned()
}

#[test]
fn executable_holders_do_not_recover_portable_module_ownership() {
    let source = interpreter_production_source();

    for forbidden in [
        "ExecutionModuleOwnerKind::Direct",
        "Direct(Arc<DreamModule>)",
        "return_module: Option<Arc<DreamModule>>",
        "dispatch_module: Option<Arc<DreamModule>>",
        "module_table: Option<Arc<HashMap<AtomIndex, Arc<DreamModule>>>>",
        "module_table: Option<Arc<std::collections::HashMap<AtomIndex, Arc<DreamModule>>>>",
    ] {
        assert!(
            !source.contains(forbidden),
            "executable holders must not recover a raw portable module owner: {forbidden}"
        );
    }

    let owner = lexical_section(
        &source,
        "enum ExecutionModuleOwnerKind {",
        "impl ExecutionModuleOwner {",
    );
    assert!(owner.contains("Activated(Arc<ActivatedExecutionModule>)"));
    assert!(owner.contains("Callable(CallableGenerationLease)"));
    assert!(owner.contains("PendingOnLoad(PendingOnLoadExecutionLease)"));

    let trace = lexical_section(
        &source,
        "struct TraceCallerContext<'a> {",
        "impl TraceCallerContext<'_> {",
    );
    assert!(trace.contains("cur_module: ExecutionModuleDispatchBorrow"));

    let snapshot = lexical_section(
        &source,
        "struct ExecStateSnapshot<'a> {",
        "fn process_info_self_exec_state(",
    );
    assert!(snapshot.contains("cur_module: ExecutionModuleDispatchBorrow"));
}

#[test]
fn dispatch_and_metadata_paths_keep_the_exact_activation_owner() {
    let source = interpreter_production_source();

    let hot = lexical_section(
        &source,
        "fn dispatch_instr<const JIT: bool>(",
        "fn with_canonical_state(",
    );
    assert!(hot.contains("module: &ExecutionModuleDispatchBorrow"));

    let cold = lexical_section(&source, "fn dispatch_cold(", "fn op_marker(");
    assert!(cold.contains("module: &ExecutionModuleDispatchBorrow"));

    let select = lexical_section(&source, "fn op_select_val(", "fn op_is_tuple(");
    assert!(select.contains("module: &ExecutionModuleDispatchBorrow"));
    assert!(select.contains("module.shared()"));

    let prepare_select = rust_item(&source, "fn prepare_select_val(");
    assert!(has_immediate_prefix(
        &source,
        prepare_select,
        "#[cfg(feature = \"term-heap-kernel-migration\")]\n    "
    ));
    assert!(prepare_select.contains("owner: ExecutionModuleDispatchBorrow"));
    assert!(prepare_select.contains("holder.owner.same_dispatch_owner(&owner)"));
    assert_eq!(
        prepare_select
            .matches("owner: ResidentActivatedOperandOwner::Execution")
            .count(),
        2,
        "literal and case coordinates retain the exact activated owner role"
    );
    ordered(
        prepare_select,
        &[
            "owner: owner.shared(),",
            "\n                owner,",
            "values: activated.into_boxed_slice()",
        ],
    );

    let backtrace = lexical_section(&source, "fn build_backtrace_text(", "fn prepend_file_line(");
    assert!(backtrace.contains("cur_module: &ExecutionModuleDispatchBorrow"));

    let stacktrace = lexical_section(
        &source,
        "fn build_stacktrace_term(",
        "fn rewrite_boot_driver_tail(",
    );
    assert!(stacktrace.contains("cur_module: &ExecutionModuleDispatchBorrow"));

    for forbidden in [
        "dest.module.atom()",
        "dest.function.atom()",
        "self.cur_module.name.atom()",
        "cur_module.name.atom()",
        "f.name.atom()",
    ] {
        assert!(
            !source.contains(forbidden),
            "portable atom loci must resolve through their exact activated owner: {forbidden}"
        );
    }
}

#[test]
fn fun_admission_fails_closed_without_the_code_server() {
    let source = interpreter_production_source();

    let local = rust_item(&source, "pub(crate) fn acquire_local_fun_generation(");
    assert!(local.contains("let Some(server) = code_server else"));
    assert!(local.contains("return LocalFunGeneration::Unloaded"));
    assert!(!local.contains("ExecutionModuleOwner::activated"));
    assert!(!local.contains("ActivatedExecutionModule"));

    let selected_local = rust_item(&source, "fn acquire_selected_local_fun_generation(");
    assert!(has_immediate_prefix(
        &source,
        selected_local,
        "#[cfg(feature = \"term-heap-kernel-migration\")]\n"
    ));
    assert!(selected_local.contains("let Some(server) = code_server else"));
    assert!(selected_local.contains("return LocalFunGeneration::Unloaded"));
    assert!(selected_local.contains("admit_local_fun_identity("));
    assert!(
        selected_local
            .contains("LocalFunGeneration::Callable(ExecutionModuleOwner::callable(lease))")
    );
    assert!(!selected_local.contains("ExecutionModuleOwner::activated"));
    assert!(!selected_local.contains("ActivatedExecutionModule"));

    let external = rust_item(&source, "fn acquire_external_fun_generation(");
    assert!(external.contains("let server = code_server?"));
    assert!(external.contains("admit_current_module(module.atom())"));
    assert!(external.contains(".map(ExecutionModuleOwner::callable)"));
    assert!(!external.contains("acquire_current_for_dispatch"));
    assert!(!external.contains("ExecutionModuleOwner::activated"));
    assert!(!external.contains("module_table"));
    assert!(!external.contains("active_direct_generation"));

    assert!(!source.contains("active_direct_generation"));
}
