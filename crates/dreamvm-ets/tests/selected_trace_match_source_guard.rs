//! Source guards for the selected trace match-program authority.

use std::fs;
use std::path::{Path, PathBuf};

fn workspace() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("crate directory has a workspace parent")
        .parent()
        .expect("crates directory has a workspace parent")
        .to_path_buf()
}

fn read(relative: &str) -> String {
    fs::read_to_string(workspace().join(relative))
        .unwrap_or_else(|error| panic!("read {relative}: {error}"))
}

fn declaration_body<'source>(source: &'source str, declaration: &str) -> &'source str {
    let start = source
        .find(declaration)
        .unwrap_or_else(|| panic!("missing declaration: {declaration}"));
    let body_start = source[start..]
        .find('{')
        .map(|offset| start + offset)
        .expect("declaration body opens");
    let mut depth = 0usize;
    for (offset, byte) in source.as_bytes()[body_start..].iter().enumerate() {
        match *byte {
            b'{' => depth += 1,
            b'}' => {
                depth -= 1;
                if depth == 0 {
                    return &source[start..body_start + offset + 1];
                }
            }
            _ => {}
        }
    }
    panic!("declaration body closes: {declaration}")
}

#[test]
fn selected_program_has_one_owned_source_and_no_word_bridge() {
    let source = read("crates/dreamvm-ets/src/selected_trace_match.rs");
    let program = declaration_body(&source, "pub struct SelectedTraceMatchProgram");
    assert_eq!(program.matches("source: OwnedTerm,").count(), 1);
    assert!(source.contains("cursor: Option<OwnedTermVisitCursor>"));
    assert!(source.contains("failed_source: Option<OwnedTerm>"));
    assert!(source.contains("program: Arc<SelectedTraceMatchProgram>"));

    for forbidden in [
        "OffHeapTerm",
        "ExecutionWord",
        "TermBuilder",
        "RegionSetTerm",
        "use dreamvm_term::Term",
        ": Term,",
        "&Term",
        "Vec<Term>",
        "Option<Term>",
        "from_raw(",
        "as_raw(",
        "*const",
        "*mut",
        "unsafe {",
        "cfg(any())",
    ] {
        assert!(
            !source.contains(forbidden),
            "selected trace matcher contains forbidden bridge: {forbidden}"
        );
    }
    assert!(!source.contains("pub fn into_source"));
}

#[test]
fn semantic_tokens_are_generation_and_owner_qualified() {
    let source = read("crates/dreamvm-ets/src/selected_trace_match.rs");
    for required in [
        "struct SelectedTraceProgramNode {\n    program: u64,\n    ordinal: u32,",
        "struct SelectedTraceInputPathId {\n    evaluation: u64,\n    ordinal: u32,",
        "struct SelectedTraceValueRecipeId {\n    evaluation: u64,\n    ordinal: u32,",
        "struct SelectedTraceSemanticGeneration {\n    evaluation: u64,\n    request: u64,",
        "SelectedTraceMatchEvaluationRejection::ForeignReply",
        "SelectedTraceMatchEvaluationRejection::StaleReply",
        "SelectedTraceMatchEvaluationRejection::DuplicateReply",
        "SelectedTraceMatchEvaluationRejection::ReplyKindMismatch",
    ] {
        assert!(
            source.contains(required),
            "missing qualification law: {required}"
        );
    }
}

#[test]
fn capacity_growth_is_separate_from_source_and_semantic_work() {
    let source = read("crates/dreamvm-ets/src/selected_trace_match.rs");
    for required in [
        "pub struct SelectedTraceMatchCompileCapacity",
        "pub struct SelectedTraceMatchEvaluationCapacity",
        "pub struct SelectedTraceProgramLiteralCapacity",
        "pub fn reserve_capacity(\n        &mut self,",
        "SelectedTraceMatchCompileProgress::NeedCapacity",
        "SelectedTraceMatchEvaluationProgress::NeedCapacity",
        "SelectedTraceProgramLiteralProgress::NeedCapacity",
        "SelectedTraceMatchEvaluationProgress::NeedSemantic",
    ] {
        assert!(
            source.contains(required),
            "missing bounded progress law: {required}"
        );
    }
    assert!(source.contains("path collision probe"));
    assert!(source.contains("charges every skipped source event"));
    assert!(source.contains("MAX_SELECTED_TRACE_PATTERN_NODES"));
}

#[test]
fn selected_test_graph_does_not_enable_the_legacy_arena() {
    let cargo = read("crates/dreamvm-ets/Cargo.toml");
    assert!(!cargo.contains("dreamvm-test-harness"));
}

#[test]
fn selected_opcode_table_retains_the_complete_trace_dialect() {
    let source = read("crates/dreamvm-ets/src/selected_trace_match.rs");
    for required in [
        "GetTraceControlWord",
        "SetTraceControlWord",
        "IsSequentialTrace",
        "SetSequentialTraceToken",
        "GetSequentialTraceToken",
        "Display",
        "CallerLine",
        "CurrentStacktrace",
        "current_stacktrace depth must be a nonnegative small integer",
    ] {
        assert!(
            source.contains(required),
            "missing trace opcode law: {required}"
        );
    }
    assert!(!source.contains("element index must be a small integer literal"));
}

#[test]
fn live_rootless_call_admission_uses_only_fixed_index_edges() {
    let source = read("crates/dreamvm-ets/src/selected_trace_match.rs");
    let admission = declaration_body(&source, "pub fn supports_rootless_call_v1");
    for required in [
        "self.two_children(self.root)",
        "self.three_children(clause)",
        "SelectedTracePatternOpcode::Wildcard",
        "SourceNodeKind::Nil",
    ] {
        assert!(
            admission.contains(required),
            "the rootless call admission lost its fixed shape: {required}"
        );
    }
    for forbidden in ["literal_cursor", "source_for_trace_info", "for ", "while "] {
        assert!(
            !admission.contains(forbidden),
            "the post-compile admission regained a source scan: {forbidden}"
        );
    }
}
