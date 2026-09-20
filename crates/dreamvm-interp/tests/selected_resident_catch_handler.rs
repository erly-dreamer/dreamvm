//! Selected resident catch-handler classification boundaries.

#![cfg(all(feature = "term-heap-kernel-migration", feature = "test-observability"))]

use dreamvm_interp::test_resident_catch_handler_builds_value;
use dreamvm_ir::Instruction;

#[test]
fn label_and_line_metadata_precede_catch_end_value_construction() {
    let instructions = [
        Instruction::Label { n: 1 },
        Instruction::Line { index: 0 },
        Instruction::CatchEnd { y: 0 },
    ];

    assert_eq!(
        test_resident_catch_handler_builds_value(&instructions, 0),
        Some(true),
    );
    assert_eq!(
        test_resident_catch_handler_builds_value(&instructions, instructions.len()),
        None,
    );
}

#[test]
fn try_case_handler_does_not_build_a_catch_end_value() {
    let instructions = [
        Instruction::Label { n: 1 },
        Instruction::Line { index: 0 },
        Instruction::TryCase { y: 0 },
    ];

    assert_eq!(
        test_resident_catch_handler_builds_value(&instructions, 0),
        Some(false),
    );
}
