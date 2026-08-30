//! Source guard for selected named native-record identity tests.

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
        .unwrap_or_else(|| panic!("missing native-record guard step: {needle}"))
}

#[test]
fn lowering_retains_otps_register_and_literal_atom_shape() {
    let root = workspace_root();
    let lower = read(root.join("crates/dreamvm-ir/src/lower.rs"));
    let start = lower
        .find("\"is_native_record\" => {")
        .expect("is_native_record lowering arm remains present");
    let arm = &lower[start..];
    let end = arm
        .find("\"get_record_elements\" => {")
        .expect("the following native-record lowering arm remains present");
    let arm = &arm[..end];

    assert!(arm.contains("matches!(rec, Operand::Register(_))"));
    assert!(arm.contains("require_atom(op, args, 2, \"module\")"));
    assert!(arm.contains("require_atom(op, args, 3, \"name\")"));
    assert!(!arm.contains("lower_operand(op, args, 2"));
    assert!(!arm.contains("lower_operand(op, args, 3"));
}

#[test]
fn accessible_lowering_retains_otps_register_and_literal_atom_shape() {
    let root = workspace_root();
    let lower = read(root.join("crates/dreamvm-ir/src/lower.rs"));
    let start = lower
        .find("\"is_record_accessible\" => {")
        .expect("is_record_accessible lowering arm remains present");
    let arm = &lower[start..];
    let end = arm
        .find("\"get_record_field\" => {")
        .expect("the following native-record lowering arm remains present");
    let arm = &arm[..end];

    assert!(arm.contains("matches!(rec, Operand::Register(_))"));
    assert!(arm.contains("require_atom(op, args, 2, \"scope\")"));
    assert!(!arm.contains("lower_operand(op, args, 2"));
}

#[test]
fn selected_guard_reads_once_before_branch_or_ip_mutation() {
    let root = workspace_root();
    let interp = read(root.join("crates/dreamvm-interp/src/lib.rs"));
    let guard = rust_item(&interp, "fn op_is_native_record(");
    let selected = guard
        .find("#[cfg(feature = \"term-heap-kernel-migration\")]")
        .expect("selected native-record guard exists");
    let legacy = guard
        .find("#[cfg(not(feature = \"term-heap-kernel-migration\"))]")
        .expect("legacy native-record guard is default-only");
    let selected = &guard[selected..legacy];

    let module = position(selected, "let want_module = module.atom(*rec_module);");
    let name = position(selected, "let want_name = module.atom(*name);");
    let read = position(selected, "with_lexical_operand(");
    let decision = position(selected, "return if is_match");
    assert!(module < name);
    assert!(name < read);
    assert!(read < decision);
    assert_eq!(selected.matches("with_lexical_operand(").count(), 1);
    assert!(selected.contains("with_native_record"));
    assert!(selected.contains("record.module() == want_module.atom()"));
    assert!(selected.contains("record.name() == want_name.atom()"));
    assert!(!selected[..read].contains("self.process.ip"));
    assert!(!selected[..read].contains("record_guard_fail"));
    assert!(!selected.contains("eval_operand"));
    assert!(!selected.contains("operand_atom"));
}

#[test]
fn selected_guard_has_no_scheduler_or_word_escape() {
    let root = workspace_root();
    let interp = read(root.join("crates/dreamvm-interp/src/lib.rs"));
    let guard = rust_item(&interp, "fn op_is_native_record(");
    let selected = guard
        .split("#[cfg(feature = \"term-heap-kernel-migration\")]")
        .nth(1)
        .and_then(|body| body.split("#[cfg(not(feature").next())
        .expect("selected native-record guard remains delimited");

    for forbidden in [
        "TermBuilder",
        "OffHeapTerm",
        "ExecutionWord",
        "MaterializationRequested",
        "try_reserve",
        "Vec::",
    ] {
        assert!(
            !selected.contains(forbidden),
            "forbidden authority: {forbidden}"
        );
    }
}

#[test]
fn selected_accessibility_reads_once_before_branch_or_ip_mutation() {
    let root = workspace_root();
    let interp = read(root.join("crates/dreamvm-interp/src/lib.rs"));
    let guard = rust_item(&interp, "fn op_is_record_accessible(");
    let selected = guard
        .find("#[cfg(feature = \"term-heap-kernel-migration\")]")
        .expect("selected native-record accessibility guard exists");
    let legacy = guard
        .find("#[cfg(not(feature = \"term-heap-kernel-migration\"))]")
        .expect("legacy native-record accessibility guard is default-only");
    let selected = &guard[selected..legacy];

    let scope = position(selected, "let external = module.atom(*scope)");
    let read = position(selected, "with_lexical_operand(");
    let decision = position(selected, "return if accessible");
    assert!(scope < read);
    assert!(read < decision);
    assert_eq!(selected.matches("with_lexical_operand(").count(), 1);
    assert!(selected.contains("with_native_record"));
    assert!(selected.contains("record.is_exported()"));
    assert!(selected.contains("record.module() == executing_module"));
    assert!(!selected[..read].contains("self.process.ip"));
    assert!(!selected[..read].contains("record_guard_fail"));
    assert!(!selected.contains("eval_operand"));
    assert!(!selected.contains("operand_atom"));
}

#[test]
fn selected_accessibility_has_no_scheduler_or_word_escape() {
    let root = workspace_root();
    let interp = read(root.join("crates/dreamvm-interp/src/lib.rs"));
    let guard = rust_item(&interp, "fn op_is_record_accessible(");
    let selected = guard
        .split("#[cfg(feature = \"term-heap-kernel-migration\")]")
        .nth(1)
        .and_then(|body| body.split("#[cfg(not(feature").next())
        .expect("selected native-record accessibility guard remains delimited");

    for forbidden in [
        "TermBuilder",
        "OffHeapTerm",
        "ExecutionWord",
        "MaterializationRequested",
        "try_reserve",
        "Vec::",
    ] {
        assert!(
            !selected.contains(forbidden),
            "forbidden authority: {forbidden}"
        );
    }
}
