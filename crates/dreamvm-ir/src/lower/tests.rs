use dreamvm_loader::ModuleRepr;
use dreamvm_term::BifResolver;
use erly_beam_disasm::{Opcode, Operand as DisasmOperand};

use crate::{
    FReg, Instruction, IrError, Label, LabelOffsets, LocalFunDeclarationError, Operand, Register,
};

use super::*;

mod fun_old_index_failure_order_tests {
    use erly_beam_disasm::{Function, Instruction as DisasmInstruction, Lambda};

    use super::*;

    struct NoBifs;

    impl BifResolver for NoBifs {
        fn resolve_bif(
            &self,
            _module: &erly_symbols::Atom,
            _function: &erly_symbols::Atom,
            _arity: u32,
        ) -> Option<dreamvm_term::BifRef> {
            None
        }
    }

    fn base_lambda() -> Lambda {
        Lambda {
            module: erly_symbols::Atom::known("old_index_failure_order"),
            function: erly_symbols::Atom::known("-probe/0-fun-0-"),
            arity: 0,
            label: 2,
            index: 37,
            old_index: 0,
            num_free: 0,
            old_uniq: 9,
        }
    }

    fn module_with(lambda: Lambda) -> ModuleRepr {
        let module = erly_symbols::Atom::known("old_index_failure_order");
        let function = erly_symbols::Atom::known("-probe/0-fun-0-");
        let instruction = |name, num, args: Vec<DisasmOperand>| DisasmInstruction {
            op: Opcode {
                num,
                name,
                arity: u8::try_from(args.len()).unwrap(),
                deprecated: false,
            },
            args,
            location: None,
        };
        ModuleRepr {
            source_identity: dreamvm_loader::BeamSourceIdentity::Synthetic,
            name: module.clone(),
            atoms: vec![module.clone(), function.clone()],
            exports: Vec::new(),
            imports: Vec::new(),
            locals: Vec::new(),
            label_count: 1_000,
            functions: vec![Function {
                name: function.clone(),
                arity: 0,
                entry: 2,
                instructions: vec![
                    instruction("label", 1, vec![DisasmOperand::U(1)]),
                    instruction(
                        "func_info",
                        2,
                        vec![
                            DisasmOperand::Atom(Some(module)),
                            DisasmOperand::Atom(Some(function)),
                            DisasmOperand::U(0),
                        ],
                    ),
                    instruction("label", 1, vec![DisasmOperand::U(2)]),
                    instruction("return", 19, Vec::new()),
                ],
            }],
            lambdas: vec![lambda],
            type_chunk_version: None,
            literal_image: dreamvm_loader::PortableModuleLiteralImage::new(Vec::new()),
            line_table: None,
            attributes: None,
            compile_info: None,
            md5: [0; 16],
            records: Vec::new(),
            debug_info: None,
        }
    }

    fn rejects_before_publication(module: &ModuleRepr, expected: impl FnOnce(&IrError) -> bool) {
        let error = lower(module, &NoBifs).unwrap_err();
        assert!(expected(&error), "unexpected error: {error:?}");
    }

    #[test]
    fn complete_funt_validation_rejects_every_new_row_error_before_atoms() {
        let cases = [
            (
                {
                    let mut row = base_lambda();
                    row.module = erly_symbols::Atom::known("foreign");
                    row
                },
                LocalFunDeclarationError::ModuleMismatch,
            ),
            (
                {
                    let mut row = base_lambda();
                    row.old_index = i32::MAX as u32 + 1;
                    row
                },
                LocalFunDeclarationError::LegacyIndexOverflow,
            ),
            (
                {
                    let mut row = base_lambda();
                    row.old_index = 1;
                    row
                },
                LocalFunDeclarationError::TablePositionMismatch,
            ),
            (
                {
                    let mut row = base_lambda();
                    row.num_free = 1;
                    row
                },
                LocalFunDeclarationError::FreeArityExceedsTotal,
            ),
            (
                {
                    let mut row = base_lambda();
                    row.arity = 256;
                    row
                },
                LocalFunDeclarationError::CallableArityOverflow,
            ),
            (
                {
                    let mut row = base_lambda();
                    row.label = 99;
                    row
                },
                LocalFunDeclarationError::MissingTarget,
            ),
        ];
        for (row, reason) in cases {
            rejects_before_publication(&module_with(row), |error| {
                matches!(
                    error,
                    IrError::InvalidLocalFunDeclaration { row: 0, reason: actual }
                        if *actual == reason
                )
            });
        }
    }

    #[test]
    fn ambiguous_requested_label_rejects_before_atoms() {
        let mut module = module_with(base_lambda());
        module.functions.push(Function {
            name: erly_symbols::Atom::known("other"),
            arity: 0,
            entry: 2,
            instructions: vec![DisasmInstruction {
                op: Opcode {
                    num: 1,
                    name: "label",
                    arity: 1,
                    deprecated: false,
                },
                args: vec![DisasmOperand::U(2)],
                location: None,
            }],
        });
        rejects_before_publication(&module, |error| {
            matches!(error, IrError::AmbiguousLabelOwner { label: 2 })
        });
    }

    /// OTP's loader rejects a label defined twice ("label %d defined more than
    /// once", `asm_load.c`); keeping the later offset would retarget every
    /// earlier branch and call.
    #[test]
    fn a_label_defined_twice_is_rejected() {
        let mut module = module_with(base_lambda());
        let duplicate = DisasmInstruction {
            op: Opcode {
                num: 1,
                name: "label",
                arity: 1,
                deprecated: false,
            },
            args: vec![DisasmOperand::U(1)],
            location: None,
        };
        module.functions[0].instructions.insert(3, duplicate);
        rejects_before_publication(&module, |error| {
            matches!(error, IrError::DuplicateLabel { label: 1 })
        });
    }

    /// OTP requires `0 < label < label_count` for every definition
    /// (`emu_load.c` "invalid label num"). The dense table is sized by the
    /// largest label, so a bound from the Code header also bounds memory.
    #[test]
    fn a_label_outside_the_header_count_is_rejected() {
        for (label_count, label) in [(3, 3), (3, 0), (3, u32::MAX - 15)] {
            let mut module = module_with(base_lambda());
            module.label_count = label_count;
            module.functions[0].instructions.push(DisasmInstruction {
                op: Opcode {
                    num: 1,
                    name: "label",
                    arity: 1,
                    deprecated: false,
                },
                args: vec![DisasmOperand::U(u64::from(label))],
                location: None,
            });
            rejects_before_publication(
                &module,
                |error| matches!(error, IrError::LabelOutsideCodeHeader { label: l, .. } if *l == label),
            );
        }
    }

    #[test]
    fn duplicate_funt_target_rejects_the_second_row_before_atoms() {
        let mut module = module_with(base_lambda());
        let mut duplicate = base_lambda();
        duplicate.index = 91;
        duplicate.old_index = 1;
        module.lambdas.push(duplicate);
        rejects_before_publication(&module, |error| {
            matches!(
                error,
                IrError::InvalidLocalFunDeclaration {
                    row: 1,
                    reason: LocalFunDeclarationError::DuplicateTarget,
                }
            )
        });
    }

    #[test]
    fn valid_complete_funt_reaches_portable_publication() {
        let module = lower(&module_with(base_lambda()), &NoBifs).unwrap();
        assert_eq!(module.metadata.local_funs.rows().len(), 1);
        assert_eq!(
            module.metadata.local_funs.rows()[0].old_index,
            0,
            "the validated ordinal is retained"
        );
    }
}

mod alloc_list_tests {
    use erly_beam_disasm::{Alloc, AllocKind};

    use super::super::operand::require_u_or_alloc_words;
    use super::*;

    const TEST_HEAP: Opcode = Opcode {
        num: 16,
        name: "test_heap",
        arity: 2,
        deprecated: false,
    };

    fn words(value: u64) -> Alloc {
        Alloc {
            kind: AllocKind::Words,
            value,
        }
    }

    fn heap_need(allocs: Vec<Alloc>) -> Result<u32, IrError> {
        require_u_or_alloc_words(
            TEST_HEAP,
            &[DisasmOperand::AllocList(allocs)],
            0,
            "heap_need",
        )
    }

    #[test]
    fn sums_the_entries_of_a_valid_list() {
        assert_eq!(heap_need(vec![words(4), words(6)]).unwrap(), 10);
    }

    /// OTP's `marshal_allocation_list` keeps the running sum within
    /// `ERTS_SINT32_MAX` and rejects a list longer than three entries
    /// (`beam_file.c`); a wrapped or truncated sum would be a meaningless hint.
    #[test]
    fn rejects_sums_past_the_i32_range_instead_of_wrapping() {
        for allocs in [
            vec![words(u64::from(u32::MAX))],
            vec![words(u64::from(i32::MAX as u32)), words(1)],
            vec![words(u64::MAX), words(2)],
            vec![words(1); 4],
        ] {
            let error = heap_need(allocs.clone()).expect_err("OTP rejects this list as a bad file");
            assert!(
                matches!(error, IrError::OperandMismatch { .. }),
                "{allocs:?} reported {error:?}"
            );
        }
    }
}

mod fuse_call_fun_last_tests {
    use super::*;

    /// `call_fun | deallocate D | return` fuses into `CallFunLast` in place;
    /// the now-dead `Deallocate`/`Return` are left untouched (length-preserving
    /// so IR-index-keyed side tables stay valid).
    #[test]
    fn fuses_call_fun_triple_in_place() {
        let mut code = vec![
            Instruction::CallFun { arity: 1 },
            Instruction::Deallocate { n: 2 },
            Instruction::Return,
        ];
        fuse_call_fun_last(&mut code);
        assert_eq!(
            code[0],
            Instruction::CallFunLast {
                arity: 1,
                dealloc: 2
            }
        );
        assert_eq!(code[1], Instruction::Deallocate { n: 2 });
        assert_eq!(code[2], Instruction::Return);
    }

    /// The `call_fun2` analogue fuses into `CallFun2Last`, carrying `fun_reg`.
    #[test]
    fn fuses_call_fun2_triple() {
        let mut code = vec![
            Instruction::CallFun2 {
                arity: 3,
                fun_reg: Register::X(5),
            },
            Instruction::Deallocate { n: 4 },
            Instruction::Return,
        ];
        fuse_call_fun_last(&mut code);
        assert_eq!(
            code[0],
            Instruction::CallFun2Last {
                arity: 3,
                fun_reg: Register::X(5),
                dealloc: 4
            }
        );
    }

    /// A non-tail `call_fun` (not followed by `deallocate | return`) is left as
    /// the plain `CallFun` -- only the strict triple fuses.
    #[test]
    fn leaves_non_tail_call_fun_untouched() {
        let mut code = vec![
            Instruction::CallFun { arity: 1 },
            Instruction::Return, // no Deallocate between -> not the triple
        ];
        let before = code.clone();
        fuse_call_fun_last(&mut code);
        assert_eq!(code, before);
    }

    /// A label between the ops (its own stream entry) breaks the triple, so the
    /// `call_fun` is NOT fused -- a jump target after the call must keep the
    /// non-tail return semantics.
    #[test]
    fn label_between_ops_blocks_fusion() {
        let mut code = vec![
            Instruction::CallFun { arity: 1 },
            Instruction::Label { n: 42 },
            Instruction::Deallocate { n: 1 },
            Instruction::Return,
        ];
        let before = code.clone();
        fuse_call_fun_last(&mut code);
        assert_eq!(
            code, before,
            "a label between the ops must block the fusion"
        );
    }
}

mod check_label_refs_tests {
    use super::*;

    /// Every branch target reaches validation, not just the subset an
    /// enumerated match happened to list. `Instruction::for_each_label` is
    /// exhaustive, so this covers the categories that a hand-maintained list
    /// had missed: comparison and type-test guards, float arithmetic,
    /// bitstring matching, map field tests, and native-record construction.
    #[test]
    fn rejects_an_out_of_range_label_on_every_branching_category() {
        let bad = Label(99);
        let branching = [
            Instruction::IsNe {
                fail: bad,
                a: Operand::Register(Register::X(0)),
                b: Operand::Register(Register::X(1)),
            },
            Instruction::IsBitstring {
                fail: bad,
                src: Operand::Register(Register::X(0)),
            },
            Instruction::IsFunction2 {
                fail: bad,
                src: Operand::Register(Register::X(0)),
                arity: Operand::Register(Register::X(2)),
            },
            Instruction::Fadd {
                fail: bad,
                a: FReg(0),
                b: FReg(1),
                dst: FReg(2),
            },
            Instruction::BsMatchString {
                fail: bad,
                ms: Operand::Register(Register::X(0)),
                bits: 8,
                string: vec![0],
            },
            Instruction::BsGetUtf8 {
                fail: bad,
                ms: Operand::Register(Register::X(0)),
                dst: Register::X(1),
            },
            Instruction::HasMapFields {
                fail: bad,
                src: Operand::Register(Register::X(0)),
                keys: vec![Operand::Register(Register::X(1))],
            },
            Instruction::PutRecord {
                fail: bad,
                id: Operand::Register(Register::X(0)),
                src: Operand::Register(Register::X(2)),
                dst: Register::X(1),
                live: 1,
                updates: Vec::new(),
            },
        ];

        let offsets = LabelOffsets::from_iter([(Label(1), 0usize)]);
        for instruction in branching {
            let error = check_label_refs(std::slice::from_ref(&instruction), &offsets)
                .expect_err("an out-of-range branch target must be rejected");
            assert!(
                matches!(error, IrError::LabelOutOfRange { label: 99 }),
                "{instruction:?} reported {error:?}"
            );
        }
    }

    /// `Label::NO_FAIL` is the "no branch" operand, not a target to resolve.
    #[test]
    fn accepts_the_no_fail_sentinel() {
        let offsets = LabelOffsets::from_iter([(Label(1), 0usize)]);
        let code = [
            Instruction::IsBitstring {
                fail: Label::NO_FAIL,
                src: Operand::Register(Register::X(0)),
            },
            Instruction::Jump { label: Label(1) },
        ];
        assert!(check_label_refs(&code, &offsets).is_ok());
    }
}
