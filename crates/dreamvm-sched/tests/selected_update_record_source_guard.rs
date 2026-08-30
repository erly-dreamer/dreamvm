//! Source guards for selected shallow `update_record` ownership and settlement.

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
        .unwrap_or_else(|| panic!("missing update_record step: {needle}"))
}

#[test]
fn tuple_update_is_one_shallow_prepublication_build_node() {
    let root = workspace_root();
    let storage = read(root.join("crates/dreamvm-term/src/execution_word/region_set/storage.rs"));
    let builder = rust_item(&storage, "pub fn tuple_update(");
    let initialize = rust_item(&storage, "fn initialize_term_build_tuple_update(");

    assert!(builder.contains("TermBuildNode::TupleUpdate"));
    assert!(builder.contains("*field = Some(value);"));
    assert!(builder.contains("ExistingRoot"));
    assert!(!builder.contains("TermBuilder"));
    assert!(!builder.contains("OffHeapTerm"));

    let source = position(initialize, "let tuple_word = resolve_term_build_value(");
    let arity = position(initialize, "if source_arity != fields.len()");
    let destination = position(initialize, "let payload_words =");
    let patches = position(initialize, "for (offset, update) in fields.iter()");
    assert!(source < arity);
    assert!(arity < destination);
    assert!(destination < patches);
    assert!(initialize.contains("read_initialized_draft_direct_word"));
    assert!(initialize.contains("TupleUpdateSource"));
}

#[test]
fn selected_request_is_rootless_and_reads_after_exact_preparation() {
    let root = workspace_root();
    let interp = read(root.join("crates/dreamvm-interp/src/lib.rs"));
    let request = rust_item(&interp, "pub struct UpdateRecordMaterializationRequest");
    for authority in [
        "owner: ExecutionModuleDispatchBorrow",
        "registers: Box<[Register]>",
        "activated: Box<[ResidentActivatedOperandCoordinate]>",
        "prepared_destination: ResidentOperandDestination",
        "recipe: UpdateRecordBuildRecipe",
    ] {
        assert!(request.contains(authority));
    }
    for forbidden in ["ExecutionWord", "ProcessWord", "Term,", "OffHeapTerm"] {
        assert!(!request.contains(forbidden));
    }

    let prepare = rust_item(
        &interp,
        "pub(crate) fn selected_update_record_materialization(",
    );
    let destination = position(prepare, "reserve_operand_destination(destination)");
    let boxes = position(prepare, "let registers = registers.into_boxed_slice();");
    let plan = position(prepare, "recipe.prepare_plan()?");
    let read = position(prepare, "with_lexical_operand(");
    let request = position(prepare, "UpdateRecordMaterializationRequested");
    assert!(destination < boxes);
    assert!(boxes < plan);
    assert!(plan < read);
    assert!(read < request);
    let after_read = &prepare[read..];
    assert!(!after_read.contains("try_reserve"));
    assert!(!after_read.contains("Vec::"));
    assert!(!after_read.contains("collect::<"));
}

#[test]
fn scheduler_retries_only_before_the_fused_tuple_commit() {
    let root = workspace_root();
    let kernel = read(root.join("crates/dreamvm-sched/src/process_kernel.rs"));
    let run_loop = read(root.join("crates/dreamvm-sched/src/run_loop/mod.rs"));
    let install = rust_item(
        &kernel,
        "pub(crate) fn install_running_update_record_materialization(",
    );

    let validate = position(
        install,
        ".prepare_update_record_materialization_target(&request)",
    );
    let plan = position(install, "let plan = request.prepare_plan()?");
    let root_map = position(
        install,
        ".update_record_term_build_root_map(request.registers())",
    );
    let inventory = position(install, ".with_running_root_inventory(");
    let literals = position(install, "request.prepare_literal_batch(term_lease)");
    let commit = position(install, ".install()");
    let publish = position(install, "built.publish_into(&mut value);");
    let finish = position(
        install,
        ".finish_update_record_materialization(target, value)",
    );
    assert!(validate < plan);
    assert!(plan < root_map);
    assert!(root_map < inventory);
    assert!(inventory < literals);
    assert!(literals < commit);
    assert!(commit < publish);
    assert!(publish < finish);
    let postcommit = &install[publish..];
    assert!(!postcommit.contains("return Err"));
    assert!(!postcommit.contains("map_err"));
    assert!(install.contains("Retry(request)"));
    assert!(install.contains("abort_update_record_materialization(request)"));

    assert!(run_loop.contains("PendingResidentMaterialization::UpdateRecord(request)"));
    assert!(run_loop.contains("UpdateRecordMaterializationRequested { request }"));
    assert!(run_loop.contains("InterpError::Yielded"));
}

#[test]
fn selected_commit_publishes_destination_and_ip_once() {
    let root = workspace_root();
    let interp = read(root.join("crates/dreamvm-interp/src/lib.rs"));
    let commit = rust_item(&interp, "fn commit_update_record_materialization(");
    assert_eq!(commit.matches("= value;").count(), 1);
    assert_eq!(
        commit.matches("self.ip = target.continuation_ip;").count(),
        1
    );
    assert!(!commit.contains("Result<"));
    assert!(!commit.contains('?'));
    assert!(!commit.contains("try_reserve"));

    let opcode = rust_item(&interp, "fn op_update_record(");
    assert!(opcode.contains("selected_update_record_materialization"));
    assert!(opcode.contains("MissingLexicalTermLender"));
    let selected = opcode
        .find("#[cfg(feature = \"term-heap-kernel-migration\")]")
        .expect("selected update_record branch exists");
    let legacy = opcode
        .find("#[cfg(not(feature = \"term-heap-kernel-migration\"))]")
        .expect("legacy update_record body is default-only");
    assert!(selected < legacy);
}
