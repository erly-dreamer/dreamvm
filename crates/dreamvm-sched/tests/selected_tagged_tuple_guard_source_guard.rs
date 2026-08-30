//! Source guards for selected tagged-tuple lexical projection.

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

fn cfg_prefix<'source>(source: &'source str, marker: &str) -> &'source str {
    let start = source
        .find(marker)
        .unwrap_or_else(|| panic!("missing selected tagged-tuple marker: {marker}"));
    &source[start.saturating_sub(256)..start]
}

#[test]
fn selected_tagged_tuple_projection_is_scalar_and_nonallocating() {
    let root = workspace_root();
    let store = read(root.join("crates/dreamvm-term/src/execution_word/persistent_map_store.rs"));
    let storage = read(root.join("crates/dreamvm-term/src/execution_word/region_set/storage.rs"));
    let literals =
        read(root.join("crates/dreamvm-term/src/execution_word/term_domain/module_literal.rs"));

    let core = rust_item(&store, "pub(super) fn lexical_is_tagged_tuple<");
    assert!(core.contains("source.root_value()?"));
    assert!(core.contains("source.object_header(object)?"));
    assert!(core.contains("source.object_field_value(object, 0)?"));
    assert!(core.contains("SemanticScalar::Atom(tag)"));
    assert!(core.contains("tag == expected_tag"));
    for forbidden in ["Vec<", "try_reserve", "ExecutionWord", "Term::"] {
        assert!(!core.contains(forbidden));
    }

    for projection in [
        rust_item(&storage, "pub fn is_tagged_tuple("),
        rust_item(&literals, "pub fn is_tagged_tuple("),
    ] {
        assert!(projection.contains("lexical_is_tagged_tuple"));
        assert!(projection.contains("tag.atom().as_str()"));
        assert!(!projection.contains("with_tuple_element"));
        assert!(!projection.contains("ExecutionWord"));
    }
}

#[test]
fn selected_opcode_uses_one_lexical_operand_and_cfg_closes_legacy_terms() {
    let root = workspace_root();
    let interp = read(root.join("crates/dreamvm-interp/src/lib.rs"));
    let legacy = read(root.join("crates/dreamvm-interp/src/dispatch/guards.rs"));

    let opcode = rust_item(&interp, "fn op_is_tagged_tuple(");
    assert!(opcode.contains("with_lexical_operand("));
    assert!(opcode.contains("self.cur_module.activated_module()"));
    assert!(opcode.contains("let tag = module.atom(*tag);"));
    assert!(opcode.contains("term.is_tagged_tuple(*arity as usize, tag)"));
    assert!(opcode.contains("InterpError::MissingLexicalTermLender"));
    assert_eq!(opcode.matches("self.process.ip += 1;").count(), 1);
    assert_eq!(opcode.matches("self.record_guard_fail(fail)").count(), 1);
    for forbidden in ["peek_operand", "eval_operand", "Term::", "try_reserve"] {
        assert!(!opcode.contains(forbidden));
    }

    let marker = "pub(crate) fn is_tagged_tuple<";
    assert!(
        cfg_prefix(&legacy, marker).contains("not(feature = \"term-heap-kernel-migration\")"),
        "legacy tagged-tuple Term helper remains selected-reachable",
    );
}

#[test]
fn real_fixture_retains_the_dedicated_tagged_tuple_opcode() {
    let root = workspace_root();
    let source = read(root.join("crates/dreamvm-test-fixtures/sources/guards.erl"));
    assert!(source.contains("is_record(Value, selected_tag, 2)"));
    assert!(source.contains("element(2, Value)"));
    assert!(source.contains("tagged_tuple(_) -> -3."));
}
