#![cfg(feature = "beam")]

//! Real BEAM lowering evidence for dynamic and activated map membership.

use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::{Instruction, Operand, lower};

#[test]
fn pinned_fixture_lowers_dynamic_and_activated_membership_operands() {
    let repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes("map_ops_test"))
        .expect("parse the pinned map opcode fixture");
    let mut bifs = BifTable::new();
    bifs.extend_process_bif_resolver();
    let module = lower(&repr, &bifs).expect("lower the pinned map opcode fixture");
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
