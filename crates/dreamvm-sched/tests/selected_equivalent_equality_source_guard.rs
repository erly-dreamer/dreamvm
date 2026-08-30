//! Source guard for selected BEAM equivalent equality.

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

fn selected_arm<'source>(item: &'source str, marker: &str) -> &'source str {
    item.split("#[cfg(feature = \"term-heap-kernel-migration\")]")
        .nth(1)
        .and_then(|body| body.split("#[cfg(not(feature").next())
        .unwrap_or_else(|| panic!("missing selected arm: {marker}"))
}

fn position(source: &str, needle: &str) -> usize {
    source
        .find(needle)
        .unwrap_or_else(|| panic!("missing equivalent-equality step: {needle}"))
}

#[test]
fn selected_guards_use_one_bounded_equivalent_equality_request() {
    let interp = read(workspace_root().join("crates/dreamvm-interp/src/lib.rs"));
    for marker in ["fn op_is_eq(", "fn op_is_ne("] {
        let operation = rust_item(&interp, marker);
        let selected = selected_arm(operation, marker);
        let ip = position(selected, "let ip = self.process.ip;");
        let call = position(selected, "self.selected_equality(");
        let purpose = position(
            selected,
            "PreparedLexicalSemanticPurpose::EquivalentEquality",
        );
        let writeback = position(selected, "self.process.fcalls = fcalls;");
        let decision = position(selected, "return if passed");
        assert!(ip < call);
        assert!(call < purpose);
        assert!(purpose < writeback);
        assert!(writeback < decision);
        assert_eq!(selected.matches("self.selected_equality(").count(), 1);
        for forbidden in [
            "dispatch::guards",
            "eval_operand",
            "peek_operand",
            "cmp_equiv_eq",
            "TermBuilder",
            "ExecutionWord",
        ] {
            assert!(
                !selected.contains(forbidden),
                "selected {marker} retains forbidden authority: {forbidden}",
            );
        }
    }
}

#[test]
fn interpreter_reserves_before_one_lexical_read_and_charges_every_outcome() {
    let interp = read(workspace_root().join("crates/dreamvm-interp/src/lib.rs"));
    let operation = rust_item(&interp, "fn selected_equality(");
    let barrier = position(operation, ".begin_instruction_barrier(ip, purpose)");
    let reserve = position(operation, ".try_reserve_pair_capacity(1, 0)");
    let read_gate = position(operation, "if *context.read_used_this_lease");
    let left = position(operation, "resolve_lexical_semantic_operand(left");
    let right = position(operation, "resolve_lexical_semantic_operand(right");
    let read = position(operation, "*context.read_used_this_lease = true;");
    let invoke = position(operation, "start_or_resume_lexical_semantic_operands(");
    assert!(barrier < reserve);
    assert!(reserve < read_gate);
    assert!(read_gate < left);
    assert!(left < right);
    assert!(right < read);
    assert!(read < invoke);
    assert!(operation.contains("charge_lexical_semantic_work"));
    assert!(operation.contains("PreparedLexicalSemanticWorkspaceProgress::Pending"));
    assert!(operation.contains("PreparedLexicalSemanticWorkspaceProgress::NeedCapacity"));
    assert!(operation.contains("PreparedLexicalSemanticWorkspaceProgress::Ready"));
    assert!(!operation.contains("TermBuilder"));
    assert!(!operation.contains("ExecutionWord"));
}

#[test]
fn lexical_operand_join_keeps_activated_borrows_inside_each_callback() {
    let interp = read(workspace_root().join("crates/dreamvm-interp/src/lib.rs"));
    let join = rust_item(&interp, "fn start_or_resume_lexical_semantic_operands(");
    assert_eq!(
        join.matches("terms.start_or_resume_lexical_semantic_pair(")
            .count(),
        4,
    );
    assert_eq!(join.matches(".with_term_ref(").count(), 4);
    assert!(!join.contains("let run ="));
    assert!(!join.contains("ExecutionWord::"));
}

#[test]
fn lexical_pair_engine_keeps_map_keys_exact_and_value_relation_in_retry_state() {
    let storage =
        read(workspace_root().join("crates/dreamvm-term/src/execution_word/region_set/storage.rs"));
    let operation = rust_item(&storage, "fn start_or_resume_lexical_semantic_pair_inner(");
    assert!(operation.contains("PreparedLexicalSemanticPurpose::ExactEquality"));
    assert!(operation.contains("PreparedLexicalSemanticPurpose::EquivalentEquality"));
    assert!(operation.contains("PreparedLexicalSemanticEquality::Equivalent"));
    assert!(operation.contains("SemanticObjectHeader::Map { pair_count, .. } => pair_count"));
    assert!(operation.contains("let child_equality = if index < exact_prefix"));
    assert!(operation.contains("PreparedLexicalSemanticEquality::Exact"));
    assert!(operation.contains("equality.relation()"));

    let workspace = rust_item(&storage, "pub struct PreparedLexicalSemanticWorkspace");
    assert!(workspace.contains("PreparedLexicalSemanticEquality"));
    assert!(!workspace.contains("ExecutionWord"));
    assert!(!workspace.contains("TermBuilder"));
}

#[test]
fn exact_guards_retain_the_exact_purpose() {
    let interp = read(workspace_root().join("crates/dreamvm-interp/src/lib.rs"));
    for marker in ["fn op_is_eq_exact_local(", "fn op_is_ne_exact_local("] {
        let operation = rust_item(&interp, marker);
        assert!(operation.contains("PreparedLexicalSemanticPurpose::ExactEquality"));
        assert!(!operation.contains("EquivalentEquality"));
    }
}

#[test]
fn real_compare_fixture_covers_numeric_values_and_exact_map_keys() {
    let oracle = read(
        workspace_root().join("crates/dreamvm-sched/tests/selected_equivalent_equality_oracle.rs"),
    );
    assert!(oracle.contains("fixture_bytes(FIXTURE)"));
    assert!(oracle.contains("const FIXTURE: &str = \"compare\";"));
    assert!(oracle.contains("Term::int(1)"));
    assert!(oracle.contains("Term::float(1.0)"));
    assert!(oracle.contains("Term::map_from_pairs"));
    assert!(oracle.contains("run_pinned_otp"));
}
