//! Source guards for selected tuple-element ownership and settlement.

use std::fs;
use std::path::{Path, PathBuf};

fn read(path: impl AsRef<Path>) -> String {
    fs::read_to_string(path.as_ref())
        .unwrap_or_else(|error| panic!("failed to read {}: {error}", path.as_ref().display()))
}

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("dreamvm-sched remains below <workspace>/crates")
        .to_path_buf()
}

fn rust_item<'source>(source: &'source str, marker: &str) -> &'source str {
    let start = source
        .find(marker)
        .unwrap_or_else(|| panic!("missing Rust item: {marker}"));
    let body = source[start..]
        .find('{')
        .map(|offset| start + offset)
        .unwrap_or_else(|| panic!("missing Rust item body: {marker}"));
    let mut depth = 0usize;
    for (offset, byte) in source[body..].bytes().enumerate() {
        match byte {
            b'{' => depth += 1,
            b'}' => {
                depth = depth
                    .checked_sub(1)
                    .unwrap_or_else(|| panic!("unbalanced Rust item: {marker}"));
                if depth == 0 {
                    return &source[start..=body + offset];
                }
            }
            _ => {}
        }
    }
    panic!("unterminated Rust item: {marker}")
}

fn position(source: &str, needle: &str) -> usize {
    source
        .find(needle)
        .unwrap_or_else(|| panic!("missing selected tuple step: {needle}"))
}

fn cfg_prefix<'source>(source: &'source str, marker: &str) -> &'source str {
    let start = source
        .find(marker)
        .unwrap_or_else(|| panic!("missing selected tuple marker: {marker}"));
    &source[start.saturating_sub(256)..start]
}

#[test]
fn selected_tuple_projection_never_exports_a_child_word() {
    let root = workspace_root();
    let storage = read(root.join("crates/dreamvm-term/src/execution_word/region_set/storage.rs"));
    let literals =
        read(root.join("crates/dreamvm-term/src/execution_word/term_domain/module_literal.rs"));
    let gc = read(root.join("crates/dreamvm-gc/src/heap.rs"));
    let process = read(root.join("crates/dreamvm-process/src/resident_ops.rs"));

    let resident = rust_item(&storage, "pub fn project_owner_tuple_element_into(");
    let source_validate = position(resident, "validate_owner_term_word(tuple)");
    let project = position(resident, "term.with_tuple_element(index");
    let child_validate = position(resident, "validate_owner_term_word(projected)");
    let publish = position(resident, "*output_slot = projected;");
    assert!(source_validate < project);
    assert!(project < child_validate);
    assert!(child_validate < publish);
    assert!(!resident.contains("Vec<"));
    assert!(!resident.contains("try_reserve"));

    for projection in [
        rust_item(&storage, "pub fn with_tuple_element<R>("),
        rust_item(&literals, "pub fn with_tuple_element<R>("),
    ] {
        let signature = projection
            .split_once('{')
            .map(|(signature, _)| signature)
            .expect("tuple projection has a function body");
        assert!(signature.contains("FnOnce("));
        assert!(!signature.contains("-> ExecutionWord"));
        assert!(!signature.contains("Term,"));
    }

    let heap = rust_item(&gc, "pub fn project_tuple_element_into(");
    assert!(heap.contains("project_owner_tuple_element_into"));
    let context = rust_item(&process, "pub fn project_tuple_element_into(");
    assert!(context.contains(".borrow_mut()"));
    assert!(context.contains(".project_tuple_element_into(tuple, index, output_slot)"));
}

#[test]
fn selected_opcode_prearms_destination_and_cfg_closes_the_term_helper() {
    let root = workspace_root();
    let interp = read(root.join("crates/dreamvm-interp/src/lib.rs"));
    let legacy = read(root.join("crates/dreamvm-interp/src/dispatch/data.rs"));

    let selected = rust_item(&interp, "pub(crate) fn selected_tuple_element_projection(");
    let reserve = position(selected, "reserve_operand_destination(destination)");
    let continuation = position(selected, ".checked_add(1)");
    let inspect = position(selected, "match source {");
    let resident_projection = position(selected, ".project_tuple_element_into(");
    let resident_commit = position(selected, "self.commit_tuple_element_projection(");
    assert!(reserve < continuation);
    assert!(continuation < inspect);
    assert!(inspect < resident_projection);
    assert!(resident_projection < resident_commit);
    assert!(selected.contains("with_term_ref(|term|"));
    assert!(selected.contains("TupleElementProjectionRequested"));
    assert!(!selected.contains("OffHeapTerm"));
    assert!(!selected.contains("Term::"));

    let marker = "pub(crate) fn get_tuple_element<";
    assert!(
        cfg_prefix(&legacy, marker).contains("not(feature = \"term-heap-kernel-migration\")"),
        "legacy tuple accessor remains selected-reachable",
    );
    let opcode = rust_item(&interp, "fn op_get_tuple_element(");
    assert!(opcode.contains("selected_tuple_element_projection"));
    assert!(opcode.contains("MissingLexicalTermLender"));
}

#[test]
fn activated_tuple_settlement_retries_only_before_heap_commit() {
    let root = workspace_root();
    let interp = read(root.join("crates/dreamvm-interp/src/lib.rs"));
    let kernel = read(root.join("crates/dreamvm-sched/src/process_kernel.rs"));
    let run_loop = read(root.join("crates/dreamvm-sched/src/run_loop/mod.rs"));

    let request = rust_item(&interp, "pub struct TupleElementProjectionRequest");
    for authority in [
        "owner: ExecutionModuleDispatchBorrow",
        "value: ModuleValue",
        "index: usize",
        "prepared_destination: ResidentOperandDestination",
    ] {
        assert!(request.contains(authority));
    }
    for forbidden in ["ExecutionWord", "Term,", "OffHeapTerm", "Vec<"] {
        assert!(!request.contains(forbidden));
    }

    let install = rust_item(
        &kernel,
        "pub(crate) fn install_running_tuple_element_projection(",
    );
    let validate = position(
        install,
        ".prepare_tuple_element_projection_target(&request)",
    );
    let inventory = position(install, ".with_running_root_inventory(");
    let prepare = position(install, "request.prepare_literal_batch(term_lease)");
    let commit = position(install, ".install()");
    let admitted = position(install, "let mut values = built.into_values();");
    let project = position(
        install,
        ".project_tuple_element_into(tuple, index, &mut value)",
    );
    let finish = position(install, ".finish_tuple_element_projection(target, value)");
    assert!(validate < inventory);
    assert!(inventory < prepare);
    assert!(prepare < commit);
    assert!(commit < admitted);
    assert!(admitted < project);
    assert!(project < finish);
    let postcommit = &install[admitted..];
    assert!(!postcommit.contains("return Err"));
    assert!(!postcommit.contains("map_err"));
    assert!(install.contains("Retry(request)"));
    assert!(install.contains("abort_tuple_element_projection(request)"));

    assert!(run_loop.contains("PendingResidentMaterialization::TupleElement(request)"));
    assert!(run_loop.contains("TupleElementProjectionRequested { request }"));
    assert!(run_loop.contains("InterpError::Yielded"));
}

#[test]
fn selected_tuple_commit_publishes_value_and_ip_once() {
    let root = workspace_root();
    let interp = read(root.join("crates/dreamvm-interp/src/lib.rs"));
    let commit = rust_item(&interp, "fn commit_tuple_element_projection(");

    assert_eq!(commit.matches("= value;").count(), 1);
    assert_eq!(
        commit.matches("self.ip = target.continuation_ip;").count(),
        1
    );
    assert!(!commit.contains("Result<"));
    assert!(!commit.contains('?'));
    assert!(!commit.contains("try_reserve"));

    let abort = rust_item(&interp, "pub fn abort_tuple_element_projection(");
    assert!(abort.contains("prepare_tuple_element_projection_target(&request)?"));
    assert!(abort.contains("drop(request);"));
}
