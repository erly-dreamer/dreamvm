//! Source laws for selected `has_map_fields` ownership and settlement.

use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::{Instruction, Operand, lower};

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
