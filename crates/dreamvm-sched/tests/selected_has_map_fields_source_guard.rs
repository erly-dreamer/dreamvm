//! Source laws for selected `has_map_fields` ownership and settlement.

use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::{Instruction, Operand, lower};

fn declaration_body<'source>(source: &'source str, declaration: &str) -> &'source str {
    let start = source
        .find(declaration)
        .unwrap_or_else(|| panic!("missing declaration: {declaration}"));
    let body_start = source[start..]
        .find('{')
        .map(|offset| start + offset)
        .expect("declaration body must open");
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
    panic!("declaration body must close: {declaration}")
}

#[test]
fn selected_map_membership_uses_one_bounded_lexical_workspace() {
    let term = include_str!("../../dreamvm-term/src/execution_word/region_set/storage.rs");
    let workspace = declaration_body(term, "pub struct PreparedLexicalSemanticWorkspace");
    assert!(workspace.contains("operand_sequence"));
    assert!(workspace.contains("map_membership"));
    for old_authority in ["ExecutionWord", "Term,", "OffHeapTerm", "Exception"] {
        assert!(!workspace.contains(old_authority));
    }

    let engine = declaration_body(term, "fn start_or_resume_lexical_semantic_pair_inner(");
    assert!(engine.contains("PreparedLexicalSemanticPurpose::MapMembership"));
    assert!(engine.contains("SemanticObjectHeader::Map { pair_count, .. }"));
    assert!(engine.contains("PreparedLexicalSemanticResult::Membership(false)"));
    assert!(engine.contains("PreparedLexicalSemanticResult::Membership(true)"));
    assert!(engine.contains("work_charged < work_budget"));
    assert!(!engine.contains("Term::"));
    assert!(!engine.contains("OffHeapTerm"));
}

#[test]
fn selected_opcode_sequences_keys_without_register_publication() {
    let interp = include_str!("../../dreamvm-interp/src/lib.rs");
    let request = declaration_body(interp, "fn selected_has_map_fields(");
    let barrier = request
        .find("begin_instruction_barrier")
        .expect("membership arms its same-IP barrier");
    let sequence = request
        .find("begin_operand_sequence")
        .expect("membership resumes the exact key operand");
    let read = request
        .find("selected_semantic_pair")
        .expect("membership enters the bounded lexical engine");
    let advance = request
        .find("advance_operand_sequence")
        .expect("a successful key advances exactly once");
    assert!(barrier < sequence && sequence < read && read < advance);
    for old_authority in [
        "Term::",
        "OffHeapTerm",
        "ExecutionWord",
        "InterpError::Exception",
        "store_register",
        "prepared_operand_destination_slot",
    ] {
        assert!(!request.contains(old_authority));
    }

    let opcode = declaration_body(interp, "fn op_has_map_fields(");
    let selected = opcode
        .find("self.selected_has_map_fields(src, keys)")
        .expect("selected opcode reaches the lexical membership request");
    let success = opcode
        .find("self.process.ip += 1")
        .expect("successful membership advances once");
    let miss = opcode
        .find("self.record_guard_fail(fail)")
        .expect("a miss takes the guard branch without an output write");
    let legacy = opcode
        .find("dispatch::maps::has_map_fields")
        .expect("default authority remains available");
    assert!(selected < success && success < miss && miss < legacy);
}

#[test]
fn legacy_map_authority_and_scheduler_dtos_are_absent_from_selected() {
    let maps = include_str!("../../dreamvm-interp/src/dispatch/maps.rs");
    let declaration = maps
        .find("pub(crate) fn has_map_fields<")
        .expect("legacy map helper remains for default DREAM");
    let prefix = &maps[declaration.saturating_sub(160)..declaration];
    assert!(prefix.contains("#[cfg(not(feature = \"term-heap-kernel-migration\"))]"));

    for scheduler in [
        include_str!("../src/task.rs"),
        include_str!("../src/root_inventory.rs"),
        include_str!("../src/process_kernel.rs"),
        include_str!("../src/run_loop/mod.rs"),
    ] {
        assert!(!scheduler.contains("HasMapFields"));
        assert!(!scheduler.contains("MapMembership"));
    }
}

#[test]
fn real_fixture_covers_dynamic_activated_hamt_and_no_write_miss() {
    let source = include_str!("../../dreamvm-test-fixtures/sources/map_ops_test.erl");
    assert!(source.contains("#{First := _, Second := _}"));
    assert!(source.contains("#{activated_key := _}"));
    assert!(source.contains("{Result, Sentinel}"));

    let oracle = include_str!("selected_has_map_fields_oracle.rs");
    assert!(oracle.contains("Term::map_from_pairs"));
    assert!(oracle.contains("(0..40)"));
    assert!(oracle.contains("preserve_on_miss"));
    assert!(oracle.contains("run_pinned_otp"));
    assert!(oracle.contains("{absent,sentinel}"));
}

#[test]
fn pinned_fixture_lowers_dynamic_and_activated_membership_operands() {
    let repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes("map_ops_test"))
        .expect("parse the pinned map opcode fixture");
    let module = lower(&repr, &BifTable::new()).expect("lower the pinned map opcode fixture");
    let keys = module
        .instructions
        .iter()
        .filter_map(|instruction| match instruction {
            Instruction::HasMapFields { keys, .. } => Some(keys.as_slice()),
            _ => None,
        })
        .flatten()
        .collect::<Vec<_>>();
    assert!(
        keys.iter()
            .any(|operand| matches!(operand, Operand::Register(_))),
        "the fixture must carry a dynamic register key",
    );
    assert!(
        keys.iter()
            .any(|operand| matches!(operand, Operand::Literal(_))),
        "the fixture must carry an activated literal key",
    );
}
