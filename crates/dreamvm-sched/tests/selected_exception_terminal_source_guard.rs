//! Source guards for selected resident exception settlement.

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
        .unwrap_or_else(|| panic!("missing selected exception step: {needle}"))
}

#[test]
fn selected_float_and_callable_opcodes_use_scalar_lexical_projections() {
    let root = workspace_root();
    let term = read(root.join("crates/dreamvm-term/src/execution_word/region_set/storage.rs"));
    let literal =
        read(root.join("crates/dreamvm-term/src/execution_word/term_domain/module_literal.rs"));
    let interp = read(root.join("crates/dreamvm-interp/src/lib.rs"));

    for projection in [
        "pub fn exact_f64(",
        "pub fn fconv_f64(",
        "pub fn callable_arity(",
        "pub fn function_arity_argument(",
    ] {
        assert!(term.contains(projection));
        assert!(literal.contains(projection));
    }

    for (marker, required) in [
        ("fn op_fconv(", "term.fconv_f64()"),
        ("fn op_fmove_to_f_reg(", "term.exact_f64()"),
        ("fn op_is_function(", "term.callable_arity()"),
        ("fn op_is_function2(", "term.function_arity_argument()"),
    ] {
        let opcode = rust_item(&interp, marker);
        let default = position(
            opcode,
            "#[cfg(not(feature = \"term-heap-kernel-migration\"))]",
        );
        let selected = &opcode[..default];
        assert!(selected.contains("with_lexical_operand("));
        assert!(selected.contains(required));
        assert!(!selected.contains("eval_operand("));
        assert!(!selected.contains("peek_operand("));
        assert!(!selected.contains("InterpError::Exception("));
        assert!(!selected.contains("Term::"));
        assert!(!selected.contains("OffHeapTerm"));
    }

    for marker in ["fn op_fconv(", "fn op_fmove_to_f_reg("] {
        let opcode = rust_item(&interp, marker);
        let default = position(
            opcode,
            "#[cfg(not(feature = \"term-heap-kernel-migration\"))]",
        );
        assert!(opcode[..default].contains("request_error_atom_materialization(\"badarith\")"));
    }

    let function2 = rust_item(&interp, "fn op_is_function2(");
    let default = position(
        function2,
        "#[cfg(not(feature = \"term-heap-kernel-migration\"))]",
    );
    let selected = &function2[..default];
    assert!(selected.contains("LexicalFunctionArityArgument::Exact(arity)"));
    assert_eq!(selected.matches("with_lexical_operand(").count(), 2);
}
