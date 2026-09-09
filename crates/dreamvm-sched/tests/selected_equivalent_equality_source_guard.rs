//! Source guard for selected BEAM equality and arithmetic ordering.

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
fn selected_order_guards_use_one_bounded_arithmetic_order_request() {
    let interp = read(workspace_root().join("crates/dreamvm-interp/src/lib.rs"));
    for marker in [
        "fn op_is_ge_local(",
        "fn op_is_lt_local(",
        "fn op_is_ge(",
        "fn op_is_lt(",
    ] {
        let operation = rust_item(&interp, marker);
        let selected = selected_arm(operation, marker);
        assert_eq!(
            selected.matches(".selected_arithmetic_order(").count(),
            1,
            "selected {marker} must route through one arithmetic request"
        );
        for forbidden in [
            "dispatch::guards",
            "eval_operand",
            "peek_operand",
            "cmp_arith",
            "PeekedOperand",
            "TermBuilder",
        ] {
            assert!(
                !selected.contains(forbidden),
                "selected {marker} retains forbidden authority: {forbidden}",
            );
        }
    }

    let order = rust_item(&interp, "fn selected_arithmetic_order(");
    assert!(order.contains("PreparedLexicalSemanticPurpose::ArithmeticOrder"));
    assert!(order.contains("PreparedLexicalSemanticResult::Ordering(order)"));
    assert!(!order.contains("TermBuilder"));
}

#[test]
fn interpreter_reserves_before_one_lexical_read_and_charges_every_outcome() {
    let interp = read(workspace_root().join("crates/dreamvm-interp/src/lib.rs"));
    let operation = rust_item(&interp, "fn selected_semantic_pair_with_resident_operands(");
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
fn scheduler_builds_selected_dispatch_views_inside_the_task_loan() {
    let root = workspace_root();
    let task = read(root.join("crates/dreamvm-sched/src/task.rs"));
    let run_loop = read(root.join("crates/dreamvm-sched/src/run_loop/mod.rs"));

    let lender = rust_item(
        &task,
        "pub(crate) fn with_optional_lexical_semantic_workspace",
    );
    assert!(lender.contains("F: for<'scope> FnOnce("));
    assert!(lender.contains("&'scope mut ProcessImpl<P>"));
    assert!(lender.contains("Option<&'scope mut PreparedLexicalSemanticWorkspace>"));
    assert!(lender.contains("&'scope Arc<ActivatedExecutionModule>"));
    assert!(lender.contains("lend(interp, workspace, module)"));
    for forbidden in ["'static", "unsafe", ".take()"] {
        assert!(
            !lender.contains(forbidden),
            "task loan retains forbidden lifetime escape: {forbidden}",
        );
    }

    let dispatch = rust_item(&run_loop, "task.with_optional_lexical_semantic_workspace(");
    let backend = position(dispatch, "active_kernel.resident_callback_backend()");
    let term_context = position(dispatch, "dreamvm_process::ProcessTermContext::new(");
    let resident_ops = position(dispatch, "ResidentOps::bind_callbacks_with_current_heap(");
    let process_ctx = position(dispatch, "let mut proc_ctx = ProcessBifCtx {");
    let lexical_join = position(dispatch, "proc_ctx.with_lexical_semantics(");
    let run = position(dispatch, "Dispatcher::new(");
    assert!(backend < term_context);
    assert!(term_context < resident_ops);
    assert!(resident_ops < process_ctx);
    assert!(process_ctx < lexical_join);
    assert!(lexical_join < run);
    assert!(dispatch.contains("None => Dispatcher::new("));
    assert!(dispatch.contains("let wakeups = proc_ctx.wakeups;"));
    assert!(dispatch.contains("let signal_wakeups = proc_ctx.signal_wakeups;"));
    assert!(dispatch.contains("std::mem::take(&mut proc_ctx.deleted_modules)"));
}

#[test]
fn lexical_pair_engine_keeps_map_keys_exact_and_value_relation_in_retry_state() {
    let storage =
        read(workspace_root().join("crates/dreamvm-term/src/execution_word/region_set/storage.rs"));
    let operation = rust_item(
        &storage,
        "fn start_or_resume_lexical_semantic_sources_inner(",
    );
    assert!(operation.contains("PreparedLexicalSemanticPurpose::ExactEquality"));
    assert!(operation.contains("PreparedLexicalSemanticPurpose::EquivalentEquality"));
    assert!(operation.contains("PreparedLexicalSemanticPurpose::ArithmeticOrder"));
    assert!(operation.contains("PreparedLexicalSemanticRelation::EquivalentEquality"));
    assert!(operation.contains("PreparedLexicalSemanticRelation::ArithmeticOrder"));
    assert!(operation.contains("SemanticObjectHeader::Map { pair_count, .. } => pair_count"));
    assert!(operation.contains("let child_relation = if index < exact_prefix"));
    assert!(operation.contains("relation.exact_child()"));
    assert!(operation.contains("resume_lexical_scalar_order("));

    let workspace = rust_item(&storage, "pub struct PreparedLexicalSemanticWorkspace");
    assert!(workspace.contains("PreparedLexicalSemanticRelation"));
    assert!(!workspace.contains("ExecutionWord"));
    assert!(!workspace.contains("TermBuilder"));
}

#[test]
fn selected_ordering_cfg_closes_the_raw_term_comparison_lane() {
    let interp = read(workspace_root().join("crates/dreamvm-interp/src/lib.rs"));
    let dispatch = read(workspace_root().join("crates/dreamvm-interp/src/dispatch/mod.rs"));
    let cfg = "#[cfg(not(feature = \"term-heap-kernel-migration\"))]";
    assert!(dispatch.contains(&format!("{cfg}\npub(crate) mod guards;")));
    assert!(interp.contains(&format!("{cfg}\nenum PeekedOperand<'a>")));
    assert!(interp.contains(&format!("{cfg}\nfn peek_operand<'a, P: SchedulingPolicy")));
    assert!(interp.contains(&format!("{cfg}\nfn unwritten_x_nil()")));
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
    let loader = rust_item(&oracle, "fn lower_fixture(");
    assert!(loader.contains("fixture_bytes(name)"));
    assert!(oracle.contains("lower_fixture(FIXTURE)"));
    assert!(oracle.contains("const FIXTURE: &str = \"compare\";"));
    assert!(oracle.contains("Term::int(1)"));
    assert!(oracle.contains("Term::float(1.0)"));
    assert!(oracle.contains("Term::map_from_pairs"));
    assert!(oracle.contains("(\"ge\", vec![Term::int(1), Term::float(1.0)], true)"));
    assert!(oracle.contains("(\"lt\", vec![Term::int(1), Term::float(1.5)], true)"));
    assert!(oracle.contains("run_pinned_otp"));
}
