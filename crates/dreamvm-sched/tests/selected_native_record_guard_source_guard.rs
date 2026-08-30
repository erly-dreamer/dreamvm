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
fn element_lowering_retains_otps_register_atom_register_shape() {
    let root = workspace_root();
    let lower = read(root.join("crates/dreamvm-ir/src/lower.rs"));
    let start = lower
        .find("\"get_record_elements\" => {")
        .expect("get_record_elements lowering arm remains present");
    let arm = &lower[start..];
    let end = arm
        .find("\"is_record_accessible\" => {")
        .expect("the following native-record lowering arm remains present");
    let arm = &arm[..end];

    assert!(arm.contains("matches!(rec, Operand::Register(_))"));
    assert!(arm.contains("DisasmOperand::Atom(Some(field))"));
    assert!(arm.contains("operand_to_register(op, &chunk[1], \"dst\")"));
    assert!(!arm.contains("lower_operand_val"));
}

#[test]
fn field_lowering_retains_otps_register_constant_atom_register_shape() {
    let root = workspace_root();
    let lower = read(root.join("crates/dreamvm-ir/src/lower.rs"));
    let start = lower
        .find("\"get_record_field\" => {")
        .expect("get_record_field lowering arm remains present");
    let arm = &lower[start..];
    let end = arm
        .find("\"put_record\" => {")
        .expect("the following native-record lowering arm remains present");
    let arm = &arm[..end];

    assert!(arm.contains("matches!(rec, Operand::Register(_))"));
    assert!(arm.contains("matches!(id, Operand::Literal(_))"));
    assert!(arm.contains("DisasmOperand::Atom(Some(field))"));
    assert!(arm.contains("require_dst_reg(op, args, 4, \"dst\")"));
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

#[test]
fn resident_element_batch_validates_before_copying_any_output() {
    let root = workspace_root();
    let storage = read(root.join("crates/dreamvm-term/src/execution_word/region_set/storage.rs"));
    let projection = rust_item(&storage, "pub fn project_owner_native_record_fields_into(");
    let existence = position(projection, "for field in fields {");
    let validation = position(
        &projection[existence + 1..],
        "self.validate_owner_term_word",
    ) + existence
        + 1;
    let publication = position(
        projection,
        "for (field, output) in fields.iter().zip(output_slots)",
    );
    assert!(existence < validation);
    assert!(validation < publication);
    assert!(!projection[..publication].contains("*output ="));
    assert!(!projection.contains("Vec::"));
    assert!(!projection.contains("try_reserve"));
}

#[test]
fn selected_element_batch_prearms_every_terminal_before_one_projection() {
    let root = workspace_root();
    let interp = read(root.join("crates/dreamvm-interp/src/lib.rs"));
    let operation = rust_item(&interp, "pub(crate) fn selected_native_record_elements(");

    let fail_ip = position(operation, "let fail_ip = resolve_label");
    let continuation = position(operation, "let continuation_ip = self");
    let reserve = position(operation, "self.reserve_operand_destination");
    let projection = position(operation, ".project_native_record_fields_into(");
    let branch = position(operation, "self.ip = fail_ip;");
    let publication = position(
        operation,
        "*self.prepared_operand_destination_slot(prepared)",
    );
    let success = position(operation, "self.ip = continuation_ip;");
    assert!(fail_ip < continuation);
    assert!(continuation < reserve);
    assert!(reserve < projection);
    assert!(projection < branch);
    assert!(branch < publication);
    assert!(publication < success);
    assert_eq!(
        operation
            .matches(".project_native_record_fields_into(")
            .count(),
        1
    );
    assert!(!operation[projection..].contains("try_reserve"));
    assert!(!operation.contains("eval_operand"));
    assert!(!operation.contains("store_register"));
}

#[test]
fn selected_field_projection_is_atomic_before_success_branch_or_exception() {
    let root = workspace_root();
    let interp = read(root.join("crates/dreamvm-interp/src/lib.rs"));
    let operation = rust_item(&interp, "pub(crate) fn selected_native_record_field(");

    let fail = position(operation, "Some(resolve_label(owner.module(), fail)?)");
    let continuation = position(operation, "let continuation_ip = self");
    let destination = position(operation, "self.reserve_operand_destination(destination)");
    let projection = position(operation, ".project_native_record_field_into(");
    let publication = position(
        operation,
        "*self.prepared_operand_destination_slot(prepared_destination)",
    );
    let badrecord = position(operation, ".request_tagged_operand_error_materialization(");
    let badfield = position(
        operation,
        ".request_native_record_field_error_materialization(",
    );
    assert!(fail < continuation);
    assert!(continuation < destination);
    assert!(destination < projection);
    assert!(projection < publication);
    assert!(projection < badrecord);
    assert!(projection < badfield);
    assert_eq!(
        operation
            .matches(".project_native_record_field_into(")
            .count(),
        1
    );
    assert!(!operation[projection..].contains("try_reserve"));
    assert!(!operation.contains("eval_operand"));
    assert!(!operation.contains("store_register"));
}

#[test]
fn resident_field_projection_validates_before_one_unpublished_write() {
    let root = workspace_root();
    let storage = read(root.join("crates/dreamvm-term/src/execution_word/region_set/storage.rs"));
    let projection = rust_item(&storage, "pub fn project_owner_native_record_field_into(");

    let identity = position(projection, "let identity_matches = match identity");
    let field = position(
        projection,
        ".position(|candidate| candidate.atom() == field.atom())",
    );
    let validation = position(projection, "self.validate_owner_term_word(value)");
    let publication = position(projection, "*output_slot = value;");
    assert!(identity < field);
    assert!(field < validation);
    assert!(validation < publication);
    assert_eq!(projection.matches("*output_slot =").count(), 1);
    assert!(!projection.contains("Vec::"));
    assert!(!projection.contains("try_reserve"));
}

#[test]
fn selected_field_opcode_cfg_closes_the_legacy_term_path() {
    let root = workspace_root();
    let interp = read(root.join("crates/dreamvm-interp/src/lib.rs"));
    let opcode = rust_item(&interp, "fn op_get_record_field(");

    let selected = position(opcode, ".selected_native_record_field(");
    let default = position(
        opcode,
        "#[cfg(not(feature = \"term-heap-kernel-migration\"))]",
    );
    let legacy_read = position(opcode, "eval_operand(rec,");
    assert!(selected < default);
    assert!(default < legacy_read);
    assert_eq!(opcode.matches(".selected_native_record_field(").count(), 1);
}

#[test]
fn selected_record_opcodes_exclude_legacy_term_exception_helpers() {
    let root = workspace_root();
    let interp = read(root.join("crates/dreamvm-interp/src/lib.rs"));

    for helper in ["record_fail_or_raise", "operand_atom"] {
        let declaration =
            format!("#[cfg(not(feature = \"term-heap-kernel-migration\"))]\n    fn {helper}(");
        assert!(
            interp.contains(&declaration),
            "legacy helper remains selected-visible: {helper}"
        );
    }
}
