//! Source guards for selected list deconstruction ownership and settlement.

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
        .unwrap_or_else(|| panic!("missing selected list step: {needle}"))
}

fn cfg_prefix<'source>(source: &'source str, marker: &str) -> &'source str {
    let start = source
        .find(marker)
        .unwrap_or_else(|| panic!("missing selected list marker: {marker}"));
    &source[start.saturating_sub(256)..start]
}

#[test]
fn selected_list_projection_never_exports_a_child_word() {
    let root = workspace_root();
    let storage = read(root.join("crates/dreamvm-term/src/execution_word/region_set/storage.rs"));
    let literals =
        read(root.join("crates/dreamvm-term/src/execution_word/term_domain/module_literal.rs"));
    let gc = read(root.join("crates/dreamvm-gc/src/heap.rs"));
    let process = read(root.join("crates/dreamvm-process/src/resident_ops.rs"));

    let resident = rust_item(&storage, "pub fn project_owner_list_cell_into(");
    let validate = position(resident, "validate_owner_term_word(*source_slot)");
    let head_read = position(resident, "let head = source");
    let tail_read = position(resident, "let tail = source");
    let head_publish = position(resident, "*head_slot = head;");
    let tail_publish = position(resident, "*source_slot = tail;");
    assert!(validate < head_read);
    assert!(head_read < tail_read);
    assert!(tail_read < head_publish);
    assert!(head_publish < tail_publish);
    assert!(!resident.contains("Vec<"));
    assert!(!resident.contains("try_reserve"));

    let resident_ref = rust_item(&storage, "pub fn with_cons<R>(");
    let literal_ref = rust_item(&literals, "pub fn with_cons<R>(");
    for projection in [resident_ref, literal_ref] {
        let signature = projection
            .split_once('{')
            .map(|(signature, _)| signature)
            .expect("cons projection has a function body");
        assert!(signature.contains("FnOnce("));
        assert!(!signature.contains("ExecutionWord"));
        assert!(!signature.contains("Term,"));
    }

    let heap = rust_item(&gc, "pub fn project_list_cell_into(");
    assert!(heap.contains("project_owner_list_cell_into(source_slot, head_slot)"));
    let context = rust_item(&process, "pub fn project_list_cell_into(");
    assert!(context.contains(".borrow_mut()"));
    assert!(context.contains(".project_list_cell_into(source_slot, head_slot)"));
}

#[test]
fn selected_opcode_reserves_every_terminal_before_source_projection() {
    let root = workspace_root();
    let interp = read(root.join("crates/dreamvm-interp/src/lib.rs"));
    let legacy = read(root.join("crates/dreamvm-interp/src/dispatch/data.rs"));

    let selected = rust_item(&interp, "pub(crate) fn selected_list_deconstruction(");
    let reserve = position(
        selected,
        "reserve_list_deconstruction_destination(head, tail)",
    );
    let continuation = position(selected, ".checked_add(1)");
    let inspect = position(selected, "match source {");
    let resident_projection = position(selected, ".project_list_cell_into(");
    let resident_commit = position(selected, "self.commit_list_deconstruction(");
    assert!(reserve < continuation);
    assert!(continuation < inspect);
    assert!(inspect < resident_projection);
    assert!(resident_projection < resident_commit);
    assert!(selected.contains("with_term_ref(|term|"));
    assert!(selected.contains("ListDeconstructionRequested"));
    assert!(!selected.contains("OffHeapTerm"));
    assert!(!selected.contains("Term::cons"));

    for marker in [
        "pub(crate) fn get_hd<",
        "pub(crate) fn get_tl<",
        "pub(crate) fn get_list<",
    ] {
        assert!(
            cfg_prefix(&legacy, marker).contains("not(feature = \"term-heap-kernel-migration\")"),
            "legacy list deconstruction remains selected-reachable: {marker}",
        );
    }

    for marker in ["fn op_get_hd(", "fn op_get_tl(", "fn op_get_list("] {
        let opcode = rust_item(&interp, marker);
        assert!(opcode.contains("selected_list_deconstruction"));
        assert!(opcode.contains("MissingLexicalTermLender"));
    }
}

#[test]
fn activated_cons_settlement_is_retryable_only_before_heap_commit() {
    let root = workspace_root();
    let interp = read(root.join("crates/dreamvm-interp/src/lib.rs"));
    let kernel = read(root.join("crates/dreamvm-sched/src/process_kernel.rs"));
    let run_loop = read(root.join("crates/dreamvm-sched/src/run_loop/mod.rs"));

    let request = rust_item(&interp, "pub struct ListDeconstructionRequest");
    for authority in [
        "owner: ExecutionModuleDispatchBorrow",
        "value: ModuleValue",
        "destination: ListDeconstructionDestination",
    ] {
        assert!(request.contains(authority));
    }
    for forbidden in ["ExecutionWord", "Term,", "OffHeapTerm", "Vec<"] {
        assert!(!request.contains(forbidden));
    }

    let install = rust_item(
        &kernel,
        "pub(crate) fn install_running_list_deconstruction(",
    );
    let validate = position(install, ".prepare_list_deconstruction_target(&request)");
    let inventory = position(install, ".with_running_root_inventory(");
    let prepare = position(install, "request.prepare_literal_batch(term_lease)");
    let commit = position(install, ".install()");
    let committed = position(install, "let (built, _report, _retirement_incident)");
    let admitted = position(install, "let mut values = built.into_values();");
    let project = position(install, ".project_list_cell_into(&mut tail, &mut head)");
    let finish = position(install, ".finish_list_deconstruction(target, head, tail)");
    assert!(validate < inventory);
    assert!(inventory < prepare);
    assert!(prepare < commit);
    assert!(commit < committed);
    assert!(committed < admitted);
    assert!(admitted < project);
    assert!(project < finish);
    let postcommit = &install[admitted..];
    assert!(!postcommit.contains("return Err"));
    assert!(!postcommit.contains("map_err"));
    assert!(install.contains("Retry(request)"));
    assert!(install.contains("abort_list_deconstruction(request)"));

    assert!(run_loop.contains("PendingResidentMaterialization::ListDeconstruction(request)"));
    assert!(run_loop.contains("PendingResidentMaterialization::ListDeconstruction(request),"));
    assert!(run_loop.contains("InterpError::Yielded"));
}

#[test]
fn selected_list_commit_publishes_children_and_ip_once() {
    let root = workspace_root();
    let interp = read(root.join("crates/dreamvm-interp/src/lib.rs"));
    let commit = rust_item(&interp, "fn commit_list_deconstruction(");

    assert_eq!(commit.matches("= head;").count(), 2);
    assert_eq!(commit.matches("= tail;").count(), 2);
    assert_eq!(
        commit.matches("self.ip = target.continuation_ip;").count(),
        1
    );
    assert!(!commit.contains("Result<"));
    assert!(!commit.contains("?"));
    assert!(!commit.contains("try_reserve"));

    let abort = rust_item(&interp, "pub fn abort_list_deconstruction(");
    assert!(abort.contains("prepare_list_deconstruction_target(&request)?"));
    assert!(abort.contains("drop(request);"));
}
