//! OTP-29 native-record opcodes: `is_native_record`, `get_record_*`,
//! `is_record_accessible`, and `put_record`.

use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::{Instruction, IrError, Label, Operand, Register, lower};
use dreamvm_loader::{Operand as DisasmOperand, parse_beam};
use erly_symbols::Atom;
use support::{instr, opcode};

mod support;
use support::lowering::{make_bif_table, one_function_module};

// ---------------------------------------------------------------------------
// OTP-29 native-record opcodes (187, 188, 190, 191)
//
// These constructed inputs isolate operand lowering. Interpreter tests own
// the record operations' runtime semantics.
// ---------------------------------------------------------------------------

#[test]
fn is_native_record_lowers_typed_operands() {
    use std::str::FromStr;

    let module = one_function_module(
        "m",
        "f",
        1,
        2,
        vec![
            instr(opcode("label", 1, 1), vec![DisasmOperand::U(1)]),
            instr(
                opcode("func_info", 2, 3),
                vec![
                    DisasmOperand::Atom(Some(Atom::from_str("m").unwrap())),
                    DisasmOperand::Atom(Some(Atom::from_str("f").unwrap())),
                    DisasmOperand::U(1),
                ],
            ),
            instr(opcode("label", 1, 1), vec![DisasmOperand::U(2)]),
            // is_native_record/4: Lbl Rec Module Name
            instr(
                opcode("is_native_record", 187, 4),
                vec![
                    DisasmOperand::Label(4),
                    DisasmOperand::XReg(0),
                    DisasmOperand::Atom(Some(Atom::from_str("my_mod").unwrap())),
                    DisasmOperand::Atom(Some(Atom::from_str("my_rec").unwrap())),
                ],
            ),
            instr(opcode("label", 1, 1), vec![DisasmOperand::U(4)]),
            instr(opcode("return", 19, 0), vec![]),
        ],
    );

    let dm = lower(&module, &make_bif_table()).expect("lower must succeed");
    let found = dm
        .instructions
        .iter()
        .find(|i| matches!(i, Instruction::IsNativeRecord { .. }))
        .unwrap();
    if let Instruction::IsNativeRecord {
        fail,
        rec,
        module,
        name,
    } = found
    {
        assert_eq!(*fail, Label(4));
        assert_eq!(*rec, Operand::Register(Register::X(0)));
        assert!(
            matches!(module, Operand::Literal(value) if matches!(value.as_ref(), dreamvm_ir::ModuleValue::Atom(_)))
        );
        assert!(
            matches!(name, Operand::Literal(value) if matches!(value.as_ref(), dreamvm_ir::ModuleValue::Atom(_)))
        );
    }
}

#[test]
fn is_native_record_rejects_nonregister_source_and_dynamic_identity() {
    use std::str::FromStr;

    let build = |rec, module| {
        one_function_module(
            "m",
            "f",
            1,
            2,
            vec![
                instr(opcode("label", 1, 1), vec![DisasmOperand::U(1)]),
                instr(
                    opcode("func_info", 2, 3),
                    vec![
                        DisasmOperand::Atom(Some(Atom::from_str("m").unwrap())),
                        DisasmOperand::Atom(Some(Atom::from_str("f").unwrap())),
                        DisasmOperand::U(1),
                    ],
                ),
                instr(opcode("label", 1, 1), vec![DisasmOperand::U(2)]),
                instr(
                    opcode("is_native_record", 187, 4),
                    vec![
                        DisasmOperand::Label(4),
                        rec,
                        module,
                        DisasmOperand::Atom(Some(Atom::from_str("my_rec").unwrap())),
                    ],
                ),
                instr(opcode("label", 1, 1), vec![DisasmOperand::U(4)]),
                instr(opcode("return", 19, 0), vec![]),
            ],
        )
    };

    let literal_source = build(
        DisasmOperand::Atom(Some(Atom::from_str("not_a_register").unwrap())),
        DisasmOperand::Atom(Some(Atom::from_str("my_mod").unwrap())),
    );
    let error = lower(&literal_source, &make_bif_table())
        .expect_err("is_native_record source must retain an exact register");
    assert!(
        matches!(error, IrError::OperandMismatch { ref reason, .. } if reason.contains("operand rec"))
    );

    let dynamic_module = build(DisasmOperand::XReg(0), DisasmOperand::XReg(1));
    let error = lower(&dynamic_module, &make_bif_table())
        .expect_err("is_native_record module must be a literal atom");
    assert!(
        matches!(error, IrError::OperandMismatch { ref reason, .. } if reason.contains("operand module"))
    );
}

#[test]
fn get_record_elements_lowers_typed_operands() {
    use std::str::FromStr;

    let module = one_function_module(
        "m",
        "f",
        1,
        2,
        vec![
            instr(opcode("label", 1, 1), vec![DisasmOperand::U(1)]),
            instr(
                opcode("func_info", 2, 3),
                vec![
                    DisasmOperand::Atom(Some(Atom::from_str("m").unwrap())),
                    DisasmOperand::Atom(Some(Atom::from_str("f").unwrap())),
                    DisasmOperand::U(1),
                ],
            ),
            instr(opcode("label", 1, 1), vec![DisasmOperand::U(2)]),
            // get_record_elements/3: Lbl Rec Elements
            instr(
                opcode("get_record_elements", 188, 3),
                vec![
                    DisasmOperand::Label(4),
                    DisasmOperand::XReg(0),
                    DisasmOperand::List(vec![
                        DisasmOperand::Atom(Some(Atom::from_str("x").unwrap())),
                        DisasmOperand::XReg(1),
                        DisasmOperand::Atom(Some(Atom::from_str("y").unwrap())),
                        DisasmOperand::YReg(0),
                    ]),
                ],
            ),
            instr(opcode("label", 1, 1), vec![DisasmOperand::U(4)]),
            instr(opcode("return", 19, 0), vec![]),
        ],
    );

    let dm = lower(&module, &make_bif_table()).expect("lower must succeed");
    let found = dm
        .instructions
        .iter()
        .find(|i| matches!(i, Instruction::GetRecordElements { .. }))
        .unwrap();
    if let Instruction::GetRecordElements {
        fail,
        rec,
        elements,
    } = found
    {
        assert_eq!(*fail, Label(4));
        assert_eq!(*rec, Operand::Register(Register::X(0)));
        assert_eq!(elements.len(), 2);
        assert!(
            matches!(&elements[0], (Operand::Literal(value), Register::X(1)) if matches!(value.as_ref(), dreamvm_ir::ModuleValue::Atom(_)))
        );
        assert!(
            matches!(&elements[1], (Operand::Literal(value), Register::Y(0)) if matches!(value.as_ref(), dreamvm_ir::ModuleValue::Atom(_)))
        );
    }
}

#[test]
fn get_record_elements_rejects_nonregister_source_and_dynamic_field() {
    use std::str::FromStr;

    let build = |rec, field| {
        one_function_module(
            "m",
            "f",
            1,
            2,
            vec![
                instr(opcode("label", 1, 1), vec![DisasmOperand::U(1)]),
                instr(
                    opcode("func_info", 2, 3),
                    vec![
                        DisasmOperand::Atom(Some(Atom::from_str("m").unwrap())),
                        DisasmOperand::Atom(Some(Atom::from_str("f").unwrap())),
                        DisasmOperand::U(1),
                    ],
                ),
                instr(opcode("label", 1, 1), vec![DisasmOperand::U(2)]),
                instr(
                    opcode("get_record_elements", 188, 3),
                    vec![
                        DisasmOperand::Label(4),
                        rec,
                        DisasmOperand::List(vec![field, DisasmOperand::XReg(1)]),
                    ],
                ),
                instr(opcode("label", 1, 1), vec![DisasmOperand::U(4)]),
                instr(opcode("return", 19, 0), vec![]),
            ],
        )
    };

    let literal_source = build(
        DisasmOperand::Atom(Some(Atom::from_str("not_a_register").unwrap())),
        DisasmOperand::Atom(Some(Atom::from_str("x").unwrap())),
    );
    let error = lower(&literal_source, &make_bif_table())
        .expect_err("get_record_elements source must retain an exact register");
    assert!(
        matches!(error, IrError::OperandMismatch { ref reason, .. } if reason.contains("operand rec"))
    );

    let dynamic_field = build(DisasmOperand::XReg(0), DisasmOperand::XReg(2));
    let error = lower(&dynamic_field, &make_bif_table())
        .expect_err("get_record_elements fields must be literal atoms");
    assert!(
        matches!(error, IrError::OperandMismatch { ref reason, .. } if reason.contains("operand field"))
    );
}

#[test]
fn is_record_accessible_lowers_typed_operands() {
    use std::str::FromStr;

    let module = one_function_module(
        "m",
        "f",
        1,
        2,
        vec![
            instr(opcode("label", 1, 1), vec![DisasmOperand::U(1)]),
            instr(
                opcode("func_info", 2, 3),
                vec![
                    DisasmOperand::Atom(Some(Atom::from_str("m").unwrap())),
                    DisasmOperand::Atom(Some(Atom::from_str("f").unwrap())),
                    DisasmOperand::U(1),
                ],
            ),
            instr(opcode("label", 1, 1), vec![DisasmOperand::U(2)]),
            // is_record_accessible/3: Lbl Rec Scope
            instr(
                opcode("is_record_accessible", 190, 3),
                vec![
                    DisasmOperand::Label(4),
                    DisasmOperand::XReg(0),
                    DisasmOperand::Atom(Some(Atom::from_str("external").unwrap())),
                ],
            ),
            instr(opcode("label", 1, 1), vec![DisasmOperand::U(4)]),
            instr(opcode("return", 19, 0), vec![]),
        ],
    );

    let dm = lower(&module, &make_bif_table()).expect("lower must succeed");
    let found = dm
        .instructions
        .iter()
        .find(|i| matches!(i, Instruction::IsRecordAccessible { .. }))
        .unwrap();
    if let Instruction::IsRecordAccessible { fail, rec, scope } = found {
        assert_eq!(*fail, Label(4));
        assert_eq!(*rec, Operand::Register(Register::X(0)));
        assert!(
            matches!(scope, Operand::Literal(value) if matches!(value.as_ref(), dreamvm_ir::ModuleValue::Atom(_)))
        );
    }
}

#[test]
fn is_record_accessible_rejects_nonregister_source_and_dynamic_scope() {
    use std::str::FromStr;

    let build = |rec, scope| {
        one_function_module(
            "m",
            "f",
            1,
            2,
            vec![
                instr(opcode("label", 1, 1), vec![DisasmOperand::U(1)]),
                instr(
                    opcode("func_info", 2, 3),
                    vec![
                        DisasmOperand::Atom(Some(Atom::from_str("m").unwrap())),
                        DisasmOperand::Atom(Some(Atom::from_str("f").unwrap())),
                        DisasmOperand::U(1),
                    ],
                ),
                instr(opcode("label", 1, 1), vec![DisasmOperand::U(2)]),
                instr(
                    opcode("is_record_accessible", 190, 3),
                    vec![DisasmOperand::Label(4), rec, scope],
                ),
                instr(opcode("label", 1, 1), vec![DisasmOperand::U(4)]),
                instr(opcode("return", 19, 0), vec![]),
            ],
        )
    };

    let literal_source = build(
        DisasmOperand::Atom(Some(Atom::from_str("not_a_register").unwrap())),
        DisasmOperand::Atom(Some(Atom::from_str("external").unwrap())),
    );
    let error = lower(&literal_source, &make_bif_table())
        .expect_err("is_record_accessible source must retain an exact register");
    assert!(
        matches!(error, IrError::OperandMismatch { ref reason, .. } if reason.contains("operand rec"))
    );

    let dynamic_scope = build(DisasmOperand::XReg(0), DisasmOperand::XReg(1));
    let error = lower(&dynamic_scope, &make_bif_table())
        .expect_err("is_record_accessible scope must be a literal atom");
    assert!(
        matches!(error, IrError::OperandMismatch { ref reason, .. } if reason.contains("operand scope"))
    );
}

#[test]
fn get_record_field_lowers_typed_operands() {
    use std::str::FromStr;

    let module = one_function_module(
        "m",
        "f",
        1,
        2,
        vec![
            instr(opcode("label", 1, 1), vec![DisasmOperand::U(1)]),
            instr(
                opcode("func_info", 2, 3),
                vec![
                    DisasmOperand::Atom(Some(Atom::from_str("m").unwrap())),
                    DisasmOperand::Atom(Some(Atom::from_str("f").unwrap())),
                    DisasmOperand::U(1),
                ],
            ),
            instr(opcode("label", 1, 1), vec![DisasmOperand::U(2)]),
            // get_record_field/5: Lbl Rec Id Field Dst
            instr(
                opcode("get_record_field", 191, 5),
                vec![
                    DisasmOperand::Label(4),
                    DisasmOperand::XReg(0),
                    DisasmOperand::U(1),
                    DisasmOperand::Atom(Some(Atom::from_str("name").unwrap())),
                    DisasmOperand::XReg(1),
                ],
            ),
            instr(opcode("label", 1, 1), vec![DisasmOperand::U(4)]),
            instr(opcode("return", 19, 0), vec![]),
        ],
    );

    let dm = lower(&module, &make_bif_table()).expect("lower must succeed");
    let found = dm
        .instructions
        .iter()
        .find(|i| matches!(i, Instruction::GetRecordField { .. }))
        .unwrap();
    if let Instruction::GetRecordField {
        fail,
        rec,
        id,
        field,
        dst,
    } = found
    {
        assert_eq!(*fail, Label(4));
        assert_eq!(*rec, Operand::Register(Register::X(0)));
        assert!(
            matches!(id, Operand::Literal(value) if matches!(value.as_ref(), dreamvm_ir::ModuleValue::Small(1)))
        );
        assert!(
            matches!(field, Operand::Literal(value) if matches!(value.as_ref(), dreamvm_ir::ModuleValue::Atom(_)))
        );
        assert_eq!(*dst, Register::X(1));
    }
}

#[test]
fn get_record_field_rejects_nonregister_source_dynamic_id_and_dynamic_field() {
    use std::str::FromStr;

    let build = |rec, id, field| {
        one_function_module(
            "m",
            "f",
            1,
            2,
            vec![
                instr(opcode("label", 1, 1), vec![DisasmOperand::U(1)]),
                instr(
                    opcode("func_info", 2, 3),
                    vec![
                        DisasmOperand::Atom(Some(Atom::from_str("m").unwrap())),
                        DisasmOperand::Atom(Some(Atom::from_str("f").unwrap())),
                        DisasmOperand::U(1),
                    ],
                ),
                instr(opcode("label", 1, 1), vec![DisasmOperand::U(2)]),
                instr(
                    opcode("get_record_field", 191, 5),
                    vec![
                        DisasmOperand::Label(4),
                        rec,
                        id,
                        field,
                        DisasmOperand::XReg(1),
                    ],
                ),
                instr(opcode("label", 1, 1), vec![DisasmOperand::U(4)]),
                instr(opcode("return", 19, 0), vec![]),
            ],
        )
    };
    let atom = || DisasmOperand::Atom(Some(Atom::from_str("point").unwrap()));

    let error = lower(&build(atom(), atom(), atom()), &make_bif_table())
        .expect_err("get_record_field source must retain an exact register");
    assert!(
        matches!(error, IrError::OperandMismatch { ref reason, .. } if reason.contains("operand rec"))
    );

    let error = lower(
        &build(DisasmOperand::XReg(0), DisasmOperand::XReg(2), atom()),
        &make_bif_table(),
    )
    .expect_err("get_record_field identity must retain one constant");
    assert!(
        matches!(error, IrError::OperandMismatch { ref reason, .. } if reason.contains("operand id"))
    );

    let error = lower(
        &build(DisasmOperand::XReg(0), atom(), DisasmOperand::XReg(2)),
        &make_bif_table(),
    )
    .expect_err("get_record_field field must retain one atom");
    assert!(
        matches!(error, IrError::OperandMismatch { ref reason, .. } if reason.contains("operand field"))
    );
}

// ---------------------------------------------------------------------------
// put_record/6 -- OTP-29 native-record construction/update (opcode 189)
//
// These tests cover fresh creation, copy-update, and malformed operand shapes.
// Interpreter tests own record definitions, visibility, defaults, and errors.
//
// OTP source: `lib/compiler/src/genop.tab` opcode 189.
// ---------------------------------------------------------------------------

#[test]
fn put_record_nil_src_lowers_to_put_record_variant() {
    use std::str::FromStr;

    let module = one_function_module(
        "m",
        "f",
        2,
        2,
        vec![
            instr(opcode("label", 1, 1), vec![DisasmOperand::U(1)]),
            instr(
                opcode("func_info", 2, 3),
                vec![
                    DisasmOperand::Atom(Some(Atom::from_str("m").unwrap())),
                    DisasmOperand::Atom(Some(Atom::from_str("f").unwrap())),
                    DisasmOperand::U(2),
                ],
            ),
            instr(opcode("label", 1, 1), vec![DisasmOperand::U(2)]),
            // put_record/6: Lbl=0 Id=point Src=nil Dst=x0 Live=2
            //               {list,[x field_atom, x0, y field_atom, x1]}
            instr(
                opcode("put_record", 189, 6),
                vec![
                    DisasmOperand::Label(0), // fail = NO_FAIL
                    DisasmOperand::Atom(Some(Atom::from_str("point").unwrap())),
                    DisasmOperand::Atom(None), // nil = fresh creation
                    DisasmOperand::XReg(0),    // dst
                    DisasmOperand::U(2),       // live
                    DisasmOperand::List(vec![
                        DisasmOperand::Atom(Some(Atom::from_str("x").unwrap())),
                        DisasmOperand::XReg(0),
                        DisasmOperand::Atom(Some(Atom::from_str("y").unwrap())),
                        DisasmOperand::XReg(1),
                    ]),
                ],
            ),
            instr(opcode("return", 19, 0), vec![]),
        ],
    );

    let dm = lower(&module, &make_bif_table()).expect("lower must succeed");
    let found = dm
        .instructions
        .iter()
        .find(|i| matches!(i, Instruction::PutRecord { .. }))
        .unwrap_or_else(|| panic!("expected PutRecord in lowered IR"));
    if let Instruction::PutRecord {
        fail,
        id,
        src,
        dst,
        live,
        updates,
    } = found
    {
        assert_eq!(*fail, Label::NO_FAIL);
        // Id lowers as an atom literal.
        assert!(matches!(id, Operand::Literal(_)));
        // Src=nil lowers as an atom literal (empty-list / nil term).
        assert!(matches!(src, Operand::Literal(_)));
        assert_eq!(*dst, Register::X(0));
        assert_eq!(*live, 2);
        // Two field/value pairs.
        assert_eq!(updates.len(), 2);
    }
}

#[test]
fn put_record_register_src_lowers_to_put_record_variant() {
    use std::str::FromStr;

    let module = one_function_module(
        "m",
        "f",
        3,
        2,
        vec![
            instr(opcode("label", 1, 1), vec![DisasmOperand::U(1)]),
            instr(
                opcode("func_info", 2, 3),
                vec![
                    DisasmOperand::Atom(Some(Atom::from_str("m").unwrap())),
                    DisasmOperand::Atom(Some(Atom::from_str("f").unwrap())),
                    DisasmOperand::U(3),
                ],
            ),
            instr(opcode("label", 1, 1), vec![DisasmOperand::U(2)]),
            // put_record/6: Lbl=0 Id=point Src=x0 Dst=x0 Live=3
            //               {list,[x field_atom, x1, y field_atom, x2]}
            instr(
                opcode("put_record", 189, 6),
                vec![
                    DisasmOperand::Label(0), // fail = NO_FAIL
                    DisasmOperand::Atom(Some(Atom::from_str("point").unwrap())),
                    DisasmOperand::XReg(0), // src = existing record
                    DisasmOperand::XReg(0), // dst
                    DisasmOperand::U(3),    // live
                    DisasmOperand::List(vec![
                        DisasmOperand::Atom(Some(Atom::from_str("x").unwrap())),
                        DisasmOperand::XReg(1),
                        DisasmOperand::Atom(Some(Atom::from_str("y").unwrap())),
                        DisasmOperand::XReg(2),
                    ]),
                ],
            ),
            instr(opcode("return", 19, 0), vec![]),
        ],
    );

    let dm = lower(&module, &make_bif_table()).expect("lower must succeed");
    let found = dm
        .instructions
        .iter()
        .find(|i| matches!(i, Instruction::PutRecord { .. }))
        .unwrap_or_else(|| panic!("expected PutRecord in lowered IR"));
    if let Instruction::PutRecord { src, updates, .. } = found {
        // Src=x0 register for the update case.
        assert_eq!(*src, Operand::Register(Register::X(0)));
        assert_eq!(updates.len(), 2);
    }
}

#[test]
fn put_record_odd_updates_list_is_rejected() {
    use std::str::FromStr;

    let module = one_function_module(
        "m",
        "f",
        1,
        2,
        vec![
            instr(opcode("label", 1, 1), vec![DisasmOperand::U(1)]),
            instr(
                opcode("func_info", 2, 3),
                vec![
                    DisasmOperand::Atom(Some(Atom::from_str("m").unwrap())),
                    DisasmOperand::Atom(Some(Atom::from_str("f").unwrap())),
                    DisasmOperand::U(1),
                ],
            ),
            instr(opcode("label", 1, 1), vec![DisasmOperand::U(2)]),
            // Malformed: odd-length updates list (3 elements, not 4).
            instr(
                opcode("put_record", 189, 6),
                vec![
                    DisasmOperand::Label(0),
                    DisasmOperand::Atom(Some(Atom::from_str("point").unwrap())),
                    DisasmOperand::Atom(None),
                    DisasmOperand::XReg(0),
                    DisasmOperand::U(1),
                    DisasmOperand::List(vec![
                        DisasmOperand::Atom(Some(Atom::from_str("x").unwrap())),
                        DisasmOperand::XReg(0),
                        DisasmOperand::Atom(Some(Atom::from_str("y").unwrap())), // missing val
                    ]),
                ],
            ),
            instr(opcode("return", 19, 0), vec![]),
        ],
    );

    assert!(
        lower(&module, &make_bif_table()).is_err(),
        "odd-length updates list must produce a lowering error"
    );
}

#[test]
fn put_record_non_integer_live_operand_is_rejected() {
    use std::str::FromStr;

    let module = one_function_module(
        "m",
        "f",
        1,
        2,
        vec![
            instr(opcode("label", 1, 1), vec![DisasmOperand::U(1)]),
            instr(
                opcode("func_info", 2, 3),
                vec![
                    DisasmOperand::Atom(Some(Atom::from_str("m").unwrap())),
                    DisasmOperand::Atom(Some(Atom::from_str("f").unwrap())),
                    DisasmOperand::U(1),
                ],
            ),
            instr(opcode("label", 1, 1), vec![DisasmOperand::U(2)]),
            instr(
                opcode("put_record", 189, 6),
                vec![
                    DisasmOperand::Label(0),
                    DisasmOperand::Atom(Some(Atom::from_str("point").unwrap())),
                    DisasmOperand::Atom(None),
                    DisasmOperand::XReg(0),
                    DisasmOperand::Atom(Some(Atom::from_str("not_live").unwrap())),
                    DisasmOperand::List(vec![]),
                ],
            ),
            instr(opcode("return", 19, 0), vec![]),
        ],
    );

    let err = lower(&module, &make_bif_table())
        .expect_err("put_record live operand must be an unsigned integer");
    assert!(
        matches!(
            err,
            IrError::OperandMismatch { ref reason, .. } if reason.contains("live")
        ),
        "unexpected error: {err:?}"
    );
}

// ---------------------------------------------------------------------------
// put_record_test.beam lowers without error (opcode 189)
//
// Verifies that a real OTP-29.0.5 compiled `.beam` containing `put_record`
// opcodes (both Src=nil creation and Src=register update forms) loads and
// lowers without an `UnsupportedOpcode` error.
//
// The fixture is `crates/dreamvm-test-fixtures/fixtures/put_record_test.beam`,
// compiled from `crates/dreamvm-test-fixtures/sources/put_record_test.erl`
// against the mise-pinned OTP 29.0.5 toolchain.
//
// OTP source: `lib/compiler/src/genop.tab` opcode 189.
// ---------------------------------------------------------------------------

#[test]
fn put_record_test_beam_lowers_without_error() {
    let bytes = dreamvm_test_fixtures::fixture_bytes("put_record_test");

    let bif_table = BifTable::new();

    let module = parse_beam(bytes)
        .unwrap_or_else(|e| panic!("put_record_test.beam must parse cleanly: {e}"));
    lower(&module, &bif_table).unwrap_or_else(|e| {
        panic!("put_record_test.beam must lower without error (opcode 189 put_record): {e:?}")
    });
}
