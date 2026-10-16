//! Constructed-input lowering tests: per-operand and per-opcode lowering,
//! malformed input, and unsupported opcodes.

use dreamvm_ir::{
    BsStartMode, ControlFlowEdgeKind, FReg, FactBound, HeapEffect, Instruction, InstructionOffset,
    IrError, Label, ModuleValue, Operand, OperandRole, PortableModuleTermRef, RaiseEffect,
    Register, SemanticEffectKind, StatepointRoots, TypeFactKind, XRegisterClobber,
    encode_relocatable_module, lower,
};
use dreamvm_loader::{Operand as DisasmOperand, parse_beam};
use dreamvm_term::BifResolver;
use erly_beam_disasm::Instruction as DisasmInstruction;
use erly_symbols::Atom;
use support::{instr, opcode};

mod support;
use support::lowering::{make_bif_table, one_function_module, portable_etf, test_atom_image};

#[test]
fn module_atom_loci_project_only_through_the_exact_dense_image() {
    let (first, first_loci) = test_atom_image(&["dense_a", "dense_b"]);
    let (second, second_loci) = test_atom_image(&["dense_a", "dense_b"]);
    let activated = [11_u8, 29_u8];

    assert_eq!(first.project_dense(first_loci[1], &activated), Some(&29));
    assert_eq!(first.project_dense(second_loci[1], &activated), None);
    assert_eq!(second.project_dense(first_loci[1], &activated), None);
    assert_eq!(first.project_dense(first_loci[0], &[11_u8]), None);
    assert_eq!(first.get(second_loci[0]), None);
}

fn with_first_funt_index(base: &[u8], index: u32) -> Vec<u8> {
    let mut bytes = base.to_vec();
    let mut position = 12usize;
    loop {
        assert!(position + 8 <= bytes.len(), "FunT chunk must exist");
        let size =
            u32::from_be_bytes(bytes[position + 4..position + 8].try_into().unwrap()) as usize;
        if &bytes[position..position + 4] == b"FunT" {
            let payload = position + 8;
            assert!(size >= 28, "first FunT entry must be complete");
            assert!(
                payload + size <= bytes.len(),
                "FunT payload must be bounded"
            );
            assert!(
                u32::from_be_bytes(bytes[payload..payload + 4].try_into().unwrap()) > 0,
                "fixture must contain a lambda"
            );
            bytes[payload + 16..payload + 20].copy_from_slice(&index.to_be_bytes());
            return bytes;
        }
        position += 8 + size + (4 - size % 4) % 4;
    }
}

#[test]
fn lowering_keeps_funt_table_position_distinct_from_entry_index() {
    let patched = with_first_funt_index(
        dreamvm_test_fixtures::fixture_bytes("fun_roundtrip_apply_test"),
        37,
    );
    let representation = parse_beam(&patched).expect("patched FunT fixture must parse");
    let module =
        lower(&representation, &make_bif_table()).expect("patched FunT fixture must lower");
    let args = module
        .instructions
        .iter()
        .find_map(|instruction| match instruction {
            Instruction::MakeFun3(args) if args.index == 37 => Some(args),
            _ => None,
        })
        .expect("patched first FunT entry must reach MakeFun3");
    assert_eq!(args.old_index, 0);
    assert_eq!(args.index, 37);
}

#[test]
fn complete_funt_duplicates_use_first_metadata_and_last_label_target() {
    use erly_beam_disasm::{Function, Lambda};
    use std::str::FromStr;

    let module_atom = Atom::from_str("canonical_fun_table").unwrap();
    let first_name = Atom::from_str("-first/0-fun-0-").unwrap();
    let last_name = Atom::from_str("-last/0-fun-0-").unwrap();
    let first = Lambda {
        module: module_atom.clone(),
        function: last_name.clone(),
        arity: 0,
        label: 2,
        index: 37,
        old_index: 0,
        num_free: 0,
        old_uniq: 11,
    };
    let last = Lambda {
        module: module_atom.clone(),
        function: first_name.clone(),
        arity: 0,
        label: 4,
        index: 37,
        old_index: 1,
        num_free: 0,
        old_uniq: 99,
    };
    let unused = Lambda {
        module: module_atom.clone(),
        function: first_name.clone(),
        arity: 1,
        label: 3,
        index: 91,
        old_index: 2,
        num_free: 1,
        old_uniq: 123,
    };
    let make = |lambda: Lambda, dst| {
        instr(
            opcode("make_fun3", 171, 3),
            vec![
                DisasmOperand::Lambda(lambda),
                DisasmOperand::XReg(dst),
                DisasmOperand::List(Vec::new()),
            ],
        )
    };
    let functions = vec![
        Function {
            name: first_name.clone(),
            arity: 0,
            entry: 2,
            instructions: vec![
                instr(opcode("label", 1, 1), vec![DisasmOperand::U(1)]),
                instr(
                    opcode("func_info", 2, 3),
                    vec![
                        DisasmOperand::Atom(Some(module_atom.clone())),
                        DisasmOperand::Atom(Some(first_name.clone())),
                        DisasmOperand::U(0),
                    ],
                ),
                instr(opcode("label", 1, 1), vec![DisasmOperand::U(2)]),
                make(first.clone(), 0),
                instr(opcode("return", 19, 0), vec![]),
            ],
        },
        Function {
            name: last_name.clone(),
            arity: 0,
            entry: 4,
            instructions: vec![
                instr(opcode("label", 1, 1), vec![DisasmOperand::U(3)]),
                instr(
                    opcode("func_info", 2, 3),
                    vec![
                        DisasmOperand::Atom(Some(module_atom.clone())),
                        DisasmOperand::Atom(Some(last_name.clone())),
                        DisasmOperand::U(0),
                    ],
                ),
                instr(opcode("label", 1, 1), vec![DisasmOperand::U(4)]),
                make(last.clone(), 1),
                instr(opcode("return", 19, 0), vec![]),
            ],
        },
    ];
    let mut module = one_function_module("canonical_fun_table", "unused", 0, 9, Vec::new());
    module.atoms = vec![module_atom, first_name, last_name];
    module.functions = functions;
    module.lambdas = vec![first, last, unused];

    let lowered = lower(&module, &make_bif_table()).unwrap();
    let projections: Vec<_> = lowered
        .instructions
        .iter()
        .filter_map(|instruction| match instruction {
            Instruction::MakeFun3(args) => Some(args.as_ref()),
            _ => None,
        })
        .collect();
    assert_eq!(projections.len(), 2);
    for args in projections {
        assert_eq!(args.index, 37);
        assert_eq!(args.old_index, 0);
        assert_eq!(args.old_uniq, 11);
        assert_eq!(args.fun_label, 4);
        assert_eq!(
            lowered.atom(args.function).unwrap().as_str(),
            "-last/0-fun-0-"
        );
    }

    let portable_fun_roots: Vec<_> = lowered
        .literal_image
        .iter()
        .filter_map(|entry| match entry {
            PortableModuleTermRef::LocalFun(fun) => Some(fun.old_index),
            PortableModuleTermRef::Etf(_) => None,
        })
        .collect();
    assert_eq!(
        portable_fun_roots,
        [0, 1],
        "each exact zero-environment FunT row owns one root even when modern identity is shared"
    );
}

#[test]
fn literal_occurrences_retain_exact_source_indices_without_value_deduplication() {
    let equal = erly_etf::Term::Tuple(vec![erly_etf::Term::SmallInteger(41)]);
    let literal = |index| DisasmOperand::Literal {
        index: dreamvm_loader::LiteralIndex::new(index),
        value: equal.clone(),
    };
    let mut module = one_function_module(
        "literal_provenance",
        "run",
        0,
        2,
        vec![
            instr(opcode("label", 1, 1), vec![DisasmOperand::U(1)]),
            instr(
                opcode("func_info", 2, 3),
                vec![
                    DisasmOperand::Atom(Some(Atom::known("literal_provenance"))),
                    DisasmOperand::Atom(Some(Atom::known("run"))),
                    DisasmOperand::U(0),
                ],
            ),
            instr(opcode("label", 1, 1), vec![DisasmOperand::U(2)]),
            instr(
                opcode("move", 64, 2),
                vec![literal(0), DisasmOperand::XReg(0)],
            ),
            instr(
                opcode("move", 64, 2),
                vec![literal(1), DisasmOperand::XReg(1)],
            ),
            instr(
                opcode("move", 64, 2),
                vec![literal(0), DisasmOperand::XReg(2)],
            ),
            instr(opcode("return", 19, 0), Vec::new()),
        ],
    );
    module.literal_image =
        dreamvm_loader::PortableModuleLiteralImage::new(vec![equal.clone(), equal.clone()]);

    let lowered = lower(&module, &make_bif_table()).expect("lower literal provenance");
    let roots: Vec<_> = lowered
        .instructions
        .iter()
        .filter_map(|instruction| match instruction {
            Instruction::Move {
                src: Operand::Literal(value),
                ..
            } => Some(value.as_ref()),
            _ => None,
        })
        .collect();
    assert_eq!(roots.len(), 3);
    assert_eq!(
        roots[0], roots[2],
        "repeated occurrences reuse one source root"
    );
    assert_ne!(
        roots[0], roots[1],
        "equal values at distinct LitT indices remain distinct roots"
    );
    for root in roots {
        assert_eq!(portable_etf(&lowered, root), Some(&equal));
    }
}

// ---------------------------------------------------------------------------
// Operand lowering: XReg -> Register::X
// ---------------------------------------------------------------------------

#[test]
fn xreg_operand_lowers_to_register_x() {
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
                opcode("move", 64, 2),
                vec![DisasmOperand::XReg(3), DisasmOperand::XReg(0)],
            ),
            instr(opcode("return", 19, 0), vec![]),
        ],
    );

    let dm = lower(&module, &make_bif_table()).expect("lower must succeed");
    let move_instr = dm
        .instructions
        .iter()
        .find(|i| matches!(i, Instruction::Move { .. }))
        .unwrap();
    if let Instruction::Move { src, dst } = move_instr {
        assert_eq!(*src, Operand::Register(Register::X(3)));
        assert_eq!(*dst, Register::X(0));
    }
}

// ---------------------------------------------------------------------------
// Operand lowering: YReg -> Register::Y
// ---------------------------------------------------------------------------

#[test]
fn yreg_operand_lowers_to_register_y() {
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
                opcode("move", 64, 2),
                vec![DisasmOperand::YReg(2), DisasmOperand::XReg(0)],
            ),
            instr(opcode("return", 19, 0), vec![]),
        ],
    );

    let dm = lower(&module, &make_bif_table()).expect("lower must succeed");
    let move_instr = dm
        .instructions
        .iter()
        .find(|i| matches!(i, Instruction::Move { .. }))
        .unwrap();
    if let Instruction::Move { src, .. } = move_instr {
        assert_eq!(*src, Operand::Register(Register::Y(2)));
    }
}

// ---------------------------------------------------------------------------
// Operand lowering: Integer -> Literal(Int)
// ---------------------------------------------------------------------------

#[test]
fn integer_operand_lowers_to_literal_int() {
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
                opcode("move", 64, 2),
                vec![DisasmOperand::Integer(42), DisasmOperand::XReg(0)],
            ),
            instr(opcode("return", 19, 0), vec![]),
        ],
    );

    let dm = lower(&module, &make_bif_table()).expect("lower must succeed");
    let move_instr = dm
        .instructions
        .iter()
        .find(|i| matches!(i, Instruction::Move { .. }))
        .unwrap();
    if let Instruction::Move { src, .. } = move_instr {
        assert_eq!(*src, Operand::Literal(Box::new(ModuleValue::Small(42))));
    }
}

// ---------------------------------------------------------------------------
// Operand lowering: Atom(Some) -> Literal(Atom)
// ---------------------------------------------------------------------------

#[test]
fn atom_operand_lowers_to_literal_atom() {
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
                opcode("move", 64, 2),
                vec![
                    DisasmOperand::Atom(Some(Atom::from_str("ok").unwrap())),
                    DisasmOperand::XReg(0),
                ],
            ),
            instr(opcode("return", 19, 0), vec![]),
        ],
    );

    let dm = lower(&module, &make_bif_table()).expect("lower must succeed");
    let move_instr = dm
        .instructions
        .iter()
        .find(|i| matches!(i, Instruction::Move { .. }))
        .unwrap();
    if let Instruction::Move { src, .. } = move_instr {
        let ok = Atom::from_str("ok").unwrap();
        assert_eq!(
            *src,
            Operand::Literal(Box::new(ModuleValue::Atom(
                dm.atom_image.locus_of(&ok).expect("lowered ok atom locus")
            )))
        );
    }
}

// ---------------------------------------------------------------------------
// Operand lowering: Atom(None) -> Literal(Nil)
// ---------------------------------------------------------------------------

#[test]
fn nil_atom_operand_lowers_to_literal_nil() {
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
                opcode("move", 64, 2),
                vec![DisasmOperand::Atom(None), DisasmOperand::XReg(0)],
            ),
            instr(opcode("return", 19, 0), vec![]),
        ],
    );

    let dm = lower(&module, &make_bif_table()).expect("lower must succeed");
    let move_instr = dm
        .instructions
        .iter()
        .find(|i| matches!(i, Instruction::Move { .. }))
        .unwrap();
    if let Instruction::Move { src, .. } = move_instr {
        assert_eq!(*src, Operand::Literal(Box::new(ModuleValue::Nil)));
    }
}

// ---------------------------------------------------------------------------
// Operand lowering: TypedReg stripped to inner register
// ---------------------------------------------------------------------------

#[test]
fn typed_reg_operand_strips_to_inner_register() {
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
                opcode("move", 64, 2),
                vec![
                    DisasmOperand::TypedReg {
                        reg: Box::new(DisasmOperand::XReg(5)),
                        type_index: 7,
                        // BeamType: empty (no type info needed for this test;
                        // the lower pass strips the annotation and uses only the
                        // wrapped register operand).
                        typ: erly_beam_disasm::BeamType {
                            kinds: vec![],
                            numeric_range: None,
                            bitstring_unit: None,
                        },
                    },
                    DisasmOperand::XReg(0),
                ],
            ),
            instr(opcode("return", 19, 0), vec![]),
        ],
    );

    let dm = lower(&module, &make_bif_table()).expect("lower must succeed");
    let move_instr = dm
        .instructions
        .iter()
        .find(|i| matches!(i, Instruction::Move { .. }))
        .unwrap();
    if let Instruction::Move { src, .. } = move_instr {
        assert_eq!(*src, Operand::Register(Register::X(5)));
    }
}

// ---------------------------------------------------------------------------
// Operand type facts: side table populated from the `Type` chunk
//
// These prove Step 1 of the type-chunk plumbing: the lowering pass deposits a
// JIT-actionable projection of each typed-register operand into a sparse side
// table, keyed by (instruction offset, operand role), WITHOUT changing the
// produced operand stream (the golden snapshot below proves byte-identity).
// ---------------------------------------------------------------------------

/// factorial.beam (compiled with type-opt ON) annotates its accumulator with a
/// proven `{t_integer, {1, '+inf'}}` type on the `-`/`*` arithmetic operands.
/// Lowering must surface those as `Integer` facts with an independent low bound
/// (`1`) and an open high bound (`+inf`) -- the half-open-range rule.
#[test]
fn type_facts_populated_from_real_beam_with_type_chunk() {
    let bytes = dreamvm_test_fixtures::fixture_bytes("factorial");
    let module = parse_beam(bytes).unwrap();
    let dm = lower(&module, &make_bif_table()).unwrap();

    assert!(
        !dm.operand_type_facts.is_empty(),
        "factorial.beam carries typed integer arith operands; the fact table \
         must be populated"
    );

    // Collect every fact attached to a two-operand arithmetic BIF's source
    // operands. factorial's `-` and `*` each carry a `{t_integer, {1,'+inf'}}`
    // accumulator operand.
    let mut arith_source_facts = Vec::new();
    for (ip, instr) in dm.instructions.iter().enumerate() {
        if let Instruction::GcBif2 { .. } | Instruction::Bif2 { .. } = instr {
            for role in [OperandRole::A, OperandRole::B] {
                if let Some(fact) = dm.operand_type_facts.get(ip, role) {
                    arith_source_facts.push(fact);
                }
            }
        }
    }

    assert!(
        !arith_source_facts.is_empty(),
        "expected proven type facts on the factorial arithmetic operands"
    );
    // The accumulator's `{1, '+inf'}` range must round-trip as a half-open
    // fact: kind Integer (open high bound => not provably small), low Finite(1),
    // high Open. This is exactly the shape the JIT's lattice-seed / overflow
    // consumers read.
    assert!(
        arith_source_facts
            .iter()
            .any(|f| f.kind == TypeFactKind::Integer
                && f.low == FactBound::Finite(1)
                && f.high == FactBound::Open),
        "expected an Integer fact with low=Finite(1), high=Open from the \
         `{{1,'+inf'}}` accumulator range; got {arith_source_facts:?}"
    );
}

/// Version-trust gate (Step 2): the SAME real factorial.beam whose v4 Type
/// chunk populates facts, but with the version forced to v2 -- which OTP
/// discards wholesale -- must lower to an EMPTY fact table, byte-identical to a
/// build with no `Type` chunk. This is the "unknown/untrusted version degrades
/// to no-facts, never a wrong elision" invariant the JIT consumers rely on: a
/// v2 (or unknown) module's codegen sees zero facts and falls back to guards.
#[test]
fn type_facts_dropped_for_untrusted_chunk_version() {
    let bytes = dreamvm_test_fixtures::fixture_bytes("factorial");
    let mut repr = parse_beam(bytes).unwrap();

    // Baseline: the real v4 chunk populates facts and lowers to some stream.
    let trusted = lower(&repr, &make_bif_table()).unwrap();
    assert!(
        !trusted.operand_type_facts.is_empty(),
        "factorial.beam's v4 Type chunk must populate facts (trusted baseline)"
    );

    // Force an untrusted version. The gate drops every fact.
    repr.type_chunk_version = Some(2);
    let mut untrusted = lower(&repr, &make_bif_table()).unwrap();
    assert!(
        untrusted.operand_type_facts.is_empty(),
        "v2 (OTP discards it wholesale) must not be trusted; the fact table \
         must be empty"
    );

    // Normalize the one expected overlay difference, then compare the complete
    // portable wire image. Image brands are intentionally local to each lower
    // call and therefore cannot be compared through raw instruction equality.
    untrusted.operand_type_facts = trusted.operand_type_facts.clone();
    let bifs = make_bif_table();
    assert_eq!(
        encode_relocatable_module(&trusted, &bifs).unwrap(),
        encode_relocatable_module(&untrusted, &bifs).unwrap(),
        "the version gate touches only the fact overlay, never the IR stream"
    );
}

/// The `+no_type_opt` control: factorial_no_type_opt.beam is the SAME factorial
/// source compiled with `-compile([no_type_opt])`, so it carries no typed
/// registers. Lowering must (a) still succeed and produce the same arithmetic
/// instruction shape, and (b) leave the fact table EMPTY -- proving the facts
/// are a pure overlay, never a correctness dependency.
#[test]
fn type_facts_empty_for_no_type_opt_build() {
    let bytes = dreamvm_test_fixtures::fixture_bytes("factorial_no_type_opt");
    let module = parse_beam(bytes).unwrap();
    let dm = lower(&module, &make_bif_table()).unwrap();

    assert!(
        dm.operand_type_facts.is_empty(),
        "a +no_type_opt build carries no typed registers; the fact table must \
         be empty, got {} facts",
        dm.operand_type_facts.len()
    );

    // It still lowers to real arithmetic: the `*` and `-` gc_bif2s are present,
    // identical in shape to the type-opt build -- the facts are the only thing
    // that differs.
    let arith_count = dm
        .instructions
        .iter()
        .filter(|i| matches!(i, Instruction::GcBif2 { .. }))
        .count();
    assert!(
        arith_count >= 2,
        "factorial_no_type_opt must still lower its `*` and `-` arithmetic; \
         found {arith_count} GcBif2 instructions"
    );
}

/// A `TypedReg` whose decoded type is not JIT-actionable (here: an empty kind
/// set, as the strip test constructs) records NO fact -- the projection is a
/// filter, not a blanket "every TypedReg gets an entry".
#[test]
fn type_facts_skips_non_actionable_typed_reg() {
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
                opcode("move", 64, 2),
                vec![
                    DisasmOperand::TypedReg {
                        reg: Box::new(DisasmOperand::XReg(5)),
                        type_index: 7,
                        typ: erly_beam_disasm::BeamType {
                            kinds: vec![],
                            numeric_range: None,
                            bitstring_unit: None,
                        },
                    },
                    DisasmOperand::XReg(0),
                ],
            ),
            instr(opcode("return", 19, 0), vec![]),
        ],
    );

    let dm = lower(&module, &make_bif_table()).expect("lower must succeed");
    assert!(
        dm.operand_type_facts.is_empty(),
        "a TypedReg with no actionable kind must not record a fact"
    );
}

// ---------------------------------------------------------------------------
// Label offset map is correct
// ---------------------------------------------------------------------------

#[test]
fn label_offsets_map_to_correct_instruction_positions() {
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
            instr(opcode("return", 19, 0), vec![]),
        ],
    );

    let dm = lower(&module, &make_bif_table()).expect("lower must succeed");

    // Label 1 is the first instruction.
    let offset1 = *dm
        .label_offsets
        .get(&Label(1))
        .expect("Label(1) must be in map");
    assert_eq!(offset1, 0, "Label(1) must map to offset 0");
    assert!(matches!(
        dm.instructions[offset1],
        Instruction::Label { n: 1 }
    ));

    // Label 2 follows func_info.
    let offset2 = *dm
        .label_offsets
        .get(&Label(2))
        .expect("Label(2) must be in map");
    assert!(matches!(
        dm.instructions[offset2],
        Instruction::Label { n: 2 }
    ));

    // Label 2 offset > Label 1 offset.
    assert!(offset2 > offset1);
}

// ---------------------------------------------------------------------------
// Opcode: is_eq_exact
// ---------------------------------------------------------------------------

#[test]
fn is_eq_exact_lowers_correctly() {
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
                opcode("is_eq_exact", 43, 3),
                vec![
                    DisasmOperand::Label(5),
                    DisasmOperand::XReg(0),
                    DisasmOperand::Integer(0),
                ],
            ),
            // Label 5 must be defined for the bounds check to pass.
            instr(opcode("label", 1, 1), vec![DisasmOperand::U(5)]),
            instr(opcode("return", 19, 0), vec![]),
        ],
    );

    let dm = lower(&module, &make_bif_table()).expect("lower must succeed");
    let found = dm
        .instructions
        .iter()
        .find(|i| matches!(i, Instruction::IsEqExact { .. }))
        .unwrap();
    if let Instruction::IsEqExact { fail, a, b } = found {
        assert_eq!(*fail, Label(5));
        assert_eq!(*a, Operand::Register(Register::X(0)));
        assert_eq!(*b, Operand::Literal(Box::new(ModuleValue::Small(0))));
    }
}

// ---------------------------------------------------------------------------
// Opcode: is_integer
// ---------------------------------------------------------------------------

#[test]
fn is_integer_lowers_correctly() {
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
                opcode("is_integer", 45, 2),
                vec![DisasmOperand::Label(3), DisasmOperand::XReg(0)],
            ),
            // Label 3 must be defined for the bounds check to pass.
            instr(opcode("label", 1, 1), vec![DisasmOperand::U(3)]),
            instr(opcode("return", 19, 0), vec![]),
        ],
    );

    let dm = lower(&module, &make_bif_table()).expect("lower must succeed");
    let found = dm
        .instructions
        .iter()
        .find(|i| matches!(i, Instruction::IsInteger { .. }))
        .unwrap();
    if let Instruction::IsInteger { fail, src } = found {
        assert_eq!(*fail, Label(3));
        assert_eq!(*src, Operand::Register(Register::X(0)));
    }
}

// ---------------------------------------------------------------------------
// Opcode: is_atom
// ---------------------------------------------------------------------------

#[test]
fn is_atom_lowers_correctly() {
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
                opcode("is_atom", 48, 2),
                vec![DisasmOperand::Label(4), DisasmOperand::XReg(0)],
            ),
            // Label 4 must be defined for the bounds check to pass.
            instr(opcode("label", 1, 1), vec![DisasmOperand::U(4)]),
            instr(opcode("return", 19, 0), vec![]),
        ],
    );

    let dm = lower(&module, &make_bif_table()).expect("lower must succeed");
    let found = dm
        .instructions
        .iter()
        .find(|i| matches!(i, Instruction::IsAtom { .. }))
        .unwrap();
    if let Instruction::IsAtom { fail, src } = found {
        assert_eq!(*fail, Label(4));
        assert_eq!(*src, Operand::Register(Register::X(0)));
    }
}

// ---------------------------------------------------------------------------
// Opcode: allocate / allocate_heap / deallocate
// ---------------------------------------------------------------------------

#[test]
fn allocate_and_deallocate_lower_correctly() {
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
                opcode("allocate", 12, 2),
                vec![DisasmOperand::U(2), DisasmOperand::U(3)],
            ),
            instr(opcode("deallocate", 18, 1), vec![DisasmOperand::U(2)]),
            instr(opcode("return", 19, 0), vec![]),
        ],
    );

    let dm = lower(&module, &make_bif_table()).expect("lower must succeed");

    let alloc = dm
        .instructions
        .iter()
        .find(|i| matches!(i, Instruction::Allocate { .. }))
        .unwrap();
    if let Instruction::Allocate { stack_need, live } = alloc {
        assert_eq!(*stack_need, 2);
        assert_eq!(*live, 3);
    }

    let dealloc = dm
        .instructions
        .iter()
        .find(|i| matches!(i, Instruction::Deallocate { .. }))
        .unwrap();
    if let Instruction::Deallocate { n } = dealloc {
        assert_eq!(*n, 2);
    }
}

#[test]
fn allocate_heap_preserves_the_heap_need() {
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
                opcode("allocate_heap", 13, 3),
                vec![
                    DisasmOperand::U(2),
                    DisasmOperand::U(240),
                    DisasmOperand::U(1),
                ],
            ),
            instr(opcode("return", 19, 0), vec![]),
        ],
    );

    let dm = lower(&module, &make_bif_table()).expect("lower must succeed");
    assert!(dm.instructions.iter().any(|instruction| matches!(
        instruction,
        Instruction::AllocateHeap {
            stack_need: 2,
            heap_need: 240,
            live: 1,
        }
    )));
}

#[test]
fn allocate_heap_validates_the_heap_need() {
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
                opcode("allocate_heap", 13, 3),
                vec![
                    DisasmOperand::U(2),
                    DisasmOperand::Atom(Some(Atom::from_str("invalid_heap_need").unwrap())),
                    DisasmOperand::U(1),
                ],
            ),
            instr(opcode("return", 19, 0), vec![]),
        ],
    );

    let err = lower(&module, &make_bif_table())
        .expect_err("allocate_heap heap_need must have a valid allocation shape");
    assert!(
        matches!(
            err,
            IrError::OperandMismatch { ref reason, .. } if reason.contains("heap_need")
        ),
        "unexpected error: {err:?}"
    );
}

#[test]
fn discarded_operands_are_still_shape_checked() {
    use std::str::FromStr;

    let cases = [
        (
            opcode("put_map_assoc", 154, 5),
            vec![
                DisasmOperand::Label(0),
                DisasmOperand::Atom(None),
                DisasmOperand::XReg(0),
                DisasmOperand::Atom(Some(Atom::from_str("invalid_live").unwrap())),
                DisasmOperand::List(vec![]),
            ],
            "live",
        ),
        (
            opcode("put_map_exact", 155, 5),
            vec![
                DisasmOperand::Label(0),
                DisasmOperand::Atom(None),
                DisasmOperand::XReg(0),
                DisasmOperand::Atom(Some(Atom::from_str("invalid_live").unwrap())),
                DisasmOperand::List(vec![]),
            ],
            "live",
        ),
        (
            opcode("update_record", 181, 5),
            vec![
                DisasmOperand::U(0),
                DisasmOperand::U(0),
                DisasmOperand::Atom(None),
                DisasmOperand::XReg(0),
                DisasmOperand::List(vec![]),
            ],
            "hint",
        ),
    ];

    for (target_opcode, args, field) in cases {
        let module = one_function_module(
            "m",
            "f",
            0,
            2,
            vec![
                instr(opcode("label", 1, 1), vec![DisasmOperand::U(1)]),
                instr(
                    opcode("func_info", 2, 3),
                    vec![
                        DisasmOperand::Atom(Some(Atom::from_str("m").unwrap())),
                        DisasmOperand::Atom(Some(Atom::from_str("f").unwrap())),
                        DisasmOperand::U(0),
                    ],
                ),
                instr(opcode("label", 1, 1), vec![DisasmOperand::U(2)]),
                instr(target_opcode, args),
                instr(opcode("return", 19, 0), vec![]),
            ],
        );

        let err = lower(&module, &make_bif_table())
            .expect_err("discarded operands must still be validated");
        assert!(
            matches!(
                err,
                IrError::OperandMismatch { ref reason, .. } if reason.contains(field)
            ),
            "unexpected error for {field}: {err:?}"
        );
    }
}

// ---------------------------------------------------------------------------
// Opcode: call / call_only
// ---------------------------------------------------------------------------

#[test]
fn call_and_call_only_lower_correctly() {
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
                opcode("call", 4, 2),
                vec![DisasmOperand::U(1), DisasmOperand::Label(2)],
            ),
            instr(
                opcode("call_only", 6, 2),
                vec![DisasmOperand::U(1), DisasmOperand::Label(2)],
            ),
            instr(opcode("return", 19, 0), vec![]),
        ],
    );

    let dm = lower(&module, &make_bif_table()).expect("lower must succeed");

    let call = dm
        .instructions
        .iter()
        .find(|i| matches!(i, Instruction::Call { .. }))
        .unwrap();
    if let Instruction::Call { arity, label } = call {
        assert_eq!(*arity, 1);
        assert_eq!(*label, Label(2));
    }

    let call_only = dm
        .instructions
        .iter()
        .find(|i| matches!(i, Instruction::CallOnly { .. }))
        .unwrap();
    if let Instruction::CallOnly { arity, label } = call_only {
        assert_eq!(*arity, 1);
        assert_eq!(*label, Label(2));
    }
}

// ---------------------------------------------------------------------------
// Opcode: call_ext_only
// ---------------------------------------------------------------------------

#[test]
fn call_ext_only_lowers_correctly() {
    use std::str::FromStr;

    let erlang = Atom::from_str("erlang").unwrap();
    let get_mod_info = Atom::from_str("get_module_info").unwrap();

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
                opcode("call_ext_only", 78, 2),
                vec![
                    DisasmOperand::U(1),
                    DisasmOperand::ExtFunc {
                        module: erlang.clone(),
                        function: get_mod_info.clone(),
                        arity: 1,
                    },
                ],
            ),
        ],
    );

    let dm = lower(&module, &make_bif_table()).expect("lower must succeed");
    let found = dm
        .instructions
        .iter()
        .find(|i| matches!(i, Instruction::CallExtOnly { .. }))
        .unwrap();
    if let Instruction::CallExtOnly { arity, dest } = found {
        assert_eq!(*arity, 1);
        assert_eq!(dm.atom(dest.module).unwrap().as_str(), "erlang");
        assert_eq!(dm.atom(dest.function).unwrap().as_str(), "get_module_info");
        assert_eq!(dest.arity, 1);
    }
}

#[test]
fn call_ext_caches_process_bif_index_when_resolver_is_extended() {
    use std::str::FromStr;

    let erlang = Atom::from_str("erlang").unwrap();
    let self_fn = Atom::from_str("self").unwrap();

    let module = one_function_module(
        "m",
        "f",
        0,
        2,
        vec![
            instr(opcode("label", 1, 1), vec![DisasmOperand::U(1)]),
            instr(
                opcode("func_info", 2, 3),
                vec![
                    DisasmOperand::Atom(Some(Atom::from_str("m").unwrap())),
                    DisasmOperand::Atom(Some(Atom::from_str("f").unwrap())),
                    DisasmOperand::U(0),
                ],
            ),
            instr(opcode("label", 1, 1), vec![DisasmOperand::U(2)]),
            instr(
                opcode("call_ext", 77, 2),
                vec![
                    DisasmOperand::U(0),
                    DisasmOperand::ExtFunc {
                        module: erlang.clone(),
                        function: self_fn.clone(),
                        arity: 0,
                    },
                ],
            ),
            instr(opcode("return", 19, 0), vec![]),
        ],
    );

    let mut bif_table = make_bif_table();
    bif_table.extend_process_bif_resolver();
    let dm = lower(&module, &bif_table).expect("lower must succeed");
    let found = dm
        .instructions
        .iter()
        .find(|i| matches!(i, Instruction::CallExt { .. }))
        .unwrap();
    if let Instruction::CallExt { arity, dest } = found {
        assert_eq!(*arity, 0);
        assert_eq!(dest.bif_ref(), None);
        assert_eq!(
            dest.process_bif_index(),
            bif_table.resolve_process_bif_index(&erlang, &self_fn, 0)
        );
        assert!(dest.process_bif_index().is_some());
    }
}

// ---------------------------------------------------------------------------
// Opcode: gc_bif2
// ---------------------------------------------------------------------------

#[test]
fn gc_bif2_lowers_correctly() {
    use std::str::FromStr;

    let erlang = Atom::from_str("erlang").unwrap();
    let times = Atom::from_str("*").unwrap();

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
                opcode("gc_bif2", 125, 6),
                vec![
                    DisasmOperand::Label(0),
                    DisasmOperand::U(1),
                    DisasmOperand::ExtFunc {
                        module: erlang.clone(),
                        function: times.clone(),
                        arity: 2,
                    },
                    DisasmOperand::XReg(0),
                    DisasmOperand::XReg(1),
                    DisasmOperand::XReg(0),
                ],
            ),
            instr(opcode("return", 19, 0), vec![]),
        ],
    );

    let dm = lower(&module, &make_bif_table()).expect("lower must succeed");
    let found = dm
        .instructions
        .iter()
        .find(|i| matches!(i, Instruction::GcBif2 { .. }))
        .unwrap();
    if let Instruction::GcBif2 {
        fail,
        live,
        bif: _,
        a,
        b,
        dst,
    } = found
    {
        assert_eq!(*fail, Label::NO_FAIL);
        assert_eq!(*live, 1);
        assert_eq!(*a, Operand::Register(Register::X(0)));
        assert_eq!(*b, Operand::Register(Register::X(1)));
        assert_eq!(*dst, Register::X(0));
    }
}

// ---------------------------------------------------------------------------
// Malformed input: wrong operand count for is_eq_exact
// ---------------------------------------------------------------------------

#[test]
fn wrong_arg_count_produces_operand_mismatch_error() {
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
            // is_eq_exact expects 3 args; supply only 2.
            instr(
                opcode("is_eq_exact", 43, 3),
                vec![DisasmOperand::Label(5), DisasmOperand::XReg(0)],
            ),
            instr(opcode("return", 19, 0), vec![]),
        ],
    );

    let err = lower(&module, &make_bif_table()).expect_err("must fail with malformed args");
    assert!(
        matches!(err, IrError::OperandMismatch { .. }),
        "expected OperandMismatch, got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// Unsupported opcode produces UnsupportedOpcode error
// ---------------------------------------------------------------------------

#[test]
fn unsupported_opcode_produces_unsupported_error() {
    use std::str::FromStr;

    // `set_tuple_element` (opcode 67, arity 3) is a pre-OTP-29 destructive
    // tuple mutation that DREAM does not implement (zero impact on OTP-29 code;
    // see docs/reference/otp-parity-gaps.md). It reliably produces
    // UnsupportedOpcode regardless of which A-chunk is in progress.
    // (make_fun3 / bs_start_match4 / executable_line were used here previously
    // but each became a supported opcode -- executable_line now lowers to a
    // line-marker no-op for cover-compiled modules.)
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
                opcode("set_tuple_element", 67, 3),
                vec![
                    DisasmOperand::XReg(0),
                    DisasmOperand::XReg(1),
                    DisasmOperand::U(0),
                ],
            ),
            instr(opcode("return", 19, 0), vec![]),
        ],
    );

    let err = lower(&module, &make_bif_table()).expect_err("unsupported opcode must fail");
    assert!(
        matches!(err, IrError::UnsupportedOpcode(_)),
        "expected UnsupportedOpcode, got {err:?}"
    );
}

#[test]
fn lowering_rejects_bif0_target_without_otp_infallibility_contract() {
    let module = one_function_module(
        "bif0_shape",
        "run",
        0,
        2,
        vec![
            instr(opcode("label", 1, 1), vec![DisasmOperand::U(1)]),
            instr(
                opcode("func_info", 2, 3),
                vec![
                    DisasmOperand::Atom(Some(Atom::from_utf8(b"bif0_shape").unwrap())),
                    DisasmOperand::Atom(Some(Atom::from_utf8(b"run").unwrap())),
                    DisasmOperand::U(0),
                ],
            ),
            instr(opcode("label", 1, 1), vec![DisasmOperand::U(2)]),
            instr(
                opcode("bif0", 9, 2),
                vec![
                    DisasmOperand::ExtFunc {
                        module: Atom::from_utf8(b"erlang").unwrap(),
                        function: Atom::from_utf8(b"garbage_collect").unwrap(),
                        arity: 0,
                    },
                    DisasmOperand::XReg(0),
                ],
            ),
            instr(opcode("return", 19, 0), Vec::new()),
        ],
    );

    let error = lower(&module, &make_bif_table())
        .expect_err("arbitrary zero-argument calls are not bif0 operations");
    assert!(
        matches!(
            error,
            IrError::OperandMismatch { ref reason, .. }
                if reason.contains("erlang:self/0 or erlang:node/0")
        ),
        "unexpected lowering error: {error:?}"
    );
}

#[test]
fn lowering_preserves_all_bs_start_match_modes() {
    let module = one_function_module(
        "bs_start_modes",
        "run",
        1,
        2,
        vec![
            instr(opcode("label", 1, 1), vec![DisasmOperand::U(1)]),
            instr(
                opcode("func_info", 2, 3),
                vec![
                    DisasmOperand::Atom(Some(Atom::from_utf8(b"bs_start_modes").unwrap())),
                    DisasmOperand::Atom(Some(Atom::from_utf8(b"run").unwrap())),
                    DisasmOperand::U(1),
                ],
            ),
            instr(opcode("label", 1, 1), vec![DisasmOperand::U(2)]),
            instr(
                opcode("bs_start_match3", 153, 4),
                vec![
                    DisasmOperand::Atom(Some(Atom::from_utf8(b"no_fail").unwrap())),
                    DisasmOperand::XReg(0),
                    DisasmOperand::U(1),
                    DisasmOperand::XReg(1),
                ],
            ),
            instr(
                opcode("bs_start_match4", 164, 4),
                vec![
                    DisasmOperand::Atom(Some(Atom::from_utf8(b"resume").unwrap())),
                    DisasmOperand::U(2),
                    DisasmOperand::XReg(1),
                    DisasmOperand::XReg(2),
                ],
            ),
            instr(
                opcode("bs_start_match3", 153, 4),
                vec![
                    DisasmOperand::Label(3),
                    DisasmOperand::XReg(0),
                    DisasmOperand::U(1),
                    DisasmOperand::XReg(3),
                ],
            ),
            instr(opcode("return", 19, 0), Vec::new()),
            instr(opcode("label", 1, 1), vec![DisasmOperand::U(3)]),
            instr(opcode("return", 19, 0), Vec::new()),
        ],
    );

    let lowered = lower(&module, &make_bif_table()).expect("modes lower");
    assert!(matches!(
        lowered.instructions[3],
        Instruction::BsStartMatch3 {
            mode: BsStartMode::NoFail,
            ..
        }
    ));
    assert!(matches!(
        lowered.instructions[4],
        Instruction::BsStartMatch4 {
            mode: BsStartMode::Resume,
            ..
        }
    ));
    assert!(matches!(
        lowered.instructions[5],
        Instruction::BsStartMatch3 {
            mode: BsStartMode::Branch(Label(3)),
            ..
        }
    ));

    let facts = lowered
        .analyze_function(&lowered.functions[0])
        .expect("start modes have well-formed control flow");
    let no_fail = facts
        .instruction(InstructionOffset::new(3))
        .expect("no-fail facts");
    assert_eq!(no_fail.liveness_inputs().len(), 1);
    assert_eq!(
        no_fail.liveness_inputs()[0].roots,
        StatepointRoots::LiveXPrefix(1)
    );
    assert!(no_fail.effects().iter().any(|effect| matches!(
        effect.kind,
        SemanticEffectKind::Heap(HeapEffect::Ensure { words: None })
    )));
    assert!(
        no_fail
            .effects()
            .iter()
            .any(|effect| matches!(effect.kind, SemanticEffectKind::Raise(RaiseEffect::May)))
    );

    let resume = facts
        .instruction(InstructionOffset::new(4))
        .expect("resume facts");
    assert!(resume.liveness_inputs().is_empty());
    assert!(resume.effects().is_empty());
    let resume_edge = facts
        .edges()
        .iter()
        .find(|edge| edge.source == InstructionOffset::new(4))
        .expect("resume fall-through edge");
    assert!(matches!(resume_edge.kind, ControlFlowEdgeKind::FallThrough));
    assert_eq!(resume_edge.transfer.x_clobber, XRegisterClobber::Preserve);
}

#[test]
fn lowering_rejects_unknown_bs_start_match_atom() {
    let module = one_function_module(
        "bs_start_modes",
        "run",
        1,
        2,
        vec![
            instr(opcode("label", 1, 1), vec![DisasmOperand::U(1)]),
            instr(
                opcode("func_info", 2, 3),
                vec![
                    DisasmOperand::Atom(Some(Atom::from_utf8(b"bs_start_modes").unwrap())),
                    DisasmOperand::Atom(Some(Atom::from_utf8(b"run").unwrap())),
                    DisasmOperand::U(1),
                ],
            ),
            instr(opcode("label", 1, 1), vec![DisasmOperand::U(2)]),
            instr(
                opcode("bs_start_match3", 153, 4),
                vec![
                    DisasmOperand::Atom(Some(Atom::from_utf8(b"maybe").unwrap())),
                    DisasmOperand::XReg(0),
                    DisasmOperand::U(1),
                    DisasmOperand::XReg(1),
                ],
            ),
            instr(opcode("return", 19, 0), Vec::new()),
        ],
    );

    let error = lower(&module, &make_bif_table())
        .expect_err("unknown start-match atom must not collapse to no-fail");
    assert!(matches!(
        error,
        IrError::OperandMismatch { ref reason, .. }
            if reason.contains("no_fail or resume")
    ));
}

#[test]
fn lower_preserves_an_unused_declared_import() {
    let mut module = one_function_module("unused_import", "run", 0, 1, Vec::new());
    module.imports.push(erly_beam_format::Import {
        module: Atom::from_utf8(b"external_module").unwrap(),
        name: Atom::from_utf8(b"never_called").unwrap(),
        arity: 2,
    });

    let lowered = lower(&module, &make_bif_table()).unwrap();
    assert_eq!(lowered.imports.len(), 1);
    assert_eq!(
        lowered.atom(lowered.imports[0].0).unwrap().as_str(),
        "external_module"
    );
    assert_eq!(
        lowered.atom(lowered.imports[0].1).unwrap().as_str(),
        "never_called"
    );
    assert_eq!(lowered.imports[0].2, 2);
    assert!(lowered.instructions.is_empty());
}

// ---------------------------------------------------------------------------
// IrError display is non-empty for all variants
// ---------------------------------------------------------------------------

#[test]
fn ir_error_display_is_non_empty() {
    let op = opcode("some_opcode", 99, 0);

    let err = IrError::UnsupportedOpcode(op);
    assert!(!err.to_string().is_empty());

    let err2 = IrError::OperandMismatch {
        opcode: op,
        reason: "test reason".to_string(),
    };
    assert!(!err2.to_string().is_empty());

    let err3 = IrError::UnknownBif {
        module: "erlang".parse().unwrap(),
        function: "no_such_bif".parse().unwrap(),
        arity: 2,
    };
    assert!(!err3.to_string().is_empty());

    let err4 = IrError::LabelOutOfRange { label: 99 };
    assert!(!err4.to_string().is_empty());
}

// ---------------------------------------------------------------------------
// UnknownBif: lowering a BIF MFA not in the registry fails
// ---------------------------------------------------------------------------

#[test]
fn unknown_bif_produces_error() {
    use std::str::FromStr;

    // Use a BIF MFA that is definitely not in BIF_REGISTRY.
    let m = Atom::from_str("erlang").unwrap();
    let f = Atom::from_str("no_such_bif_xyz").unwrap();

    let module = one_function_module(
        "m",
        "g",
        1,
        2,
        vec![
            instr(opcode("label", 1, 1), vec![DisasmOperand::U(1)]),
            instr(
                opcode("func_info", 2, 3),
                vec![
                    DisasmOperand::Atom(Some(Atom::from_str("m").unwrap())),
                    DisasmOperand::Atom(Some(Atom::from_str("g").unwrap())),
                    DisasmOperand::U(1),
                ],
            ),
            instr(opcode("label", 1, 1), vec![DisasmOperand::U(2)]),
            instr(
                opcode("gc_bif1", 125, 5),
                vec![
                    DisasmOperand::Label(0),
                    DisasmOperand::U(1),
                    DisasmOperand::ExtFunc {
                        module: m,
                        function: f,
                        arity: 1,
                    },
                    DisasmOperand::XReg(0),
                    DisasmOperand::XReg(0),
                ],
            ),
            instr(opcode("return", 19, 0), vec![]),
        ],
    );

    let err = lower(&module, &make_bif_table()).expect_err("unknown BIF must produce error");
    assert!(
        matches!(err, IrError::UnknownBif { .. }),
        "expected UnknownBif, got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// call_last lowers as Deallocate + CallOnly
// ---------------------------------------------------------------------------

#[test]
fn call_last_lowers_as_deallocate_plus_call_only() {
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
            // call_last 1 L2 1 -- tail call + deallocate 1 slot.
            instr(
                opcode("call_last", 5, 3),
                vec![
                    DisasmOperand::U(1),
                    DisasmOperand::Label(2),
                    DisasmOperand::U(1),
                ],
            ),
        ],
    );

    let mut dm = lower(&module, &make_bif_table()).expect("lower must succeed");

    // Expect Deallocate { n: 1 } immediately before CallOnly.
    let instrs: Vec<_> = dm
        .instructions
        .iter()
        .filter(|i| {
            matches!(
                i,
                Instruction::Deallocate { .. } | Instruction::CallOnly { .. }
            )
        })
        .collect();

    assert_eq!(instrs.len(), 2, "call_last must emit Deallocate + CallOnly");
    assert!(
        matches!(instrs[0], Instruction::Deallocate { n: 1 }),
        "first instruction must be Deallocate {{ n: 1 }}, got {:?}",
        instrs[0]
    );
    assert!(
        matches!(
            instrs[1],
            Instruction::CallOnly {
                arity: 1,
                label: Label(2)
            }
        ),
        "second instruction must be CallOnly {{ arity: 1, label: L2 }}, got {:?}",
        instrs[1]
    );
    let deallocate = dm
        .instructions
        .iter()
        .position(|instruction| matches!(instruction, Instruction::Deallocate { n: 1 }))
        .expect("call_last deallocation exists");
    assert!(dm.is_source_atomic_tail_call_deallocation(deallocate));
    dm.instructions[deallocate + 1] = Instruction::Return;
    assert!(
        !dm.is_source_atomic_tail_call_deallocation(deallocate),
        "stale provenance cannot bless a mutated instruction pair"
    );
}

#[test]
fn call_ext_last_lowers_with_source_atomic_deallocation_provenance() {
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
                opcode("call_ext_last", 77, 3),
                vec![
                    DisasmOperand::U(1),
                    DisasmOperand::ExtFunc {
                        module: Atom::from_str("erlang").unwrap(),
                        function: Atom::from_str("term_to_binary").unwrap(),
                        arity: 1,
                    },
                    DisasmOperand::U(1),
                ],
            ),
        ],
    );

    let dm = lower(&module, &make_bif_table()).expect("call_ext_last lowers");
    let deallocate = dm
        .instructions
        .iter()
        .position(|instruction| matches!(instruction, Instruction::Deallocate { n: 1 }))
        .expect("call_ext_last deallocation exists");
    assert!(matches!(
        dm.instructions.get(deallocate + 1),
        Some(Instruction::CallExtOnly { arity: 1, .. })
    ));
    assert!(dm.is_source_atomic_tail_call_deallocation(deallocate));
}

// ---------------------------------------------------------------------------
// Float-arithmetic family lowering (v0.5 A3)
//
// fmove/2 (96), fconv/2 (97), fadd/4 (98), fsub/4 (99), fmul/4 (100),
// fdiv/4 (101), fnegate/3 (102). The disassembler emits float registers as
// DisasmOperand::FloatReg(n); the float-arith ops carry a leading fail label
// (always {f,0}/NO_FAIL from the OTP 24+ compiler).
// ---------------------------------------------------------------------------

/// Build a single-function module wrapping `body` between the standard
/// label/func_info/label prologue and a trailing `return`.
fn float_module(body: Vec<DisasmInstruction>) -> dreamvm_loader::ModuleRepr {
    use std::str::FromStr;
    let mut instrs = vec![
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
    ];
    instrs.extend(body);
    instrs.push(instr(opcode("return", 19, 0), vec![]));
    one_function_module("m", "f", 2, 2, instrs)
}

#[test]
fn fconv_lowers_with_freg_dst() {
    let module = float_module(vec![instr(
        opcode("fconv", 97, 2),
        vec![DisasmOperand::XReg(0), DisasmOperand::FloatReg(0)],
    )]);
    let dm = lower(&module, &make_bif_table()).expect("lower must succeed");
    let found = dm
        .instructions
        .iter()
        .find(|i| matches!(i, Instruction::Fconv { .. }))
        .expect("fconv lowered");
    if let Instruction::Fconv { src, dst } = found {
        assert_eq!(*src, Operand::Register(Register::X(0)));
        assert_eq!(*dst, FReg(0));
    }
}

#[test]
fn fmove_into_freg_lowers_to_fmove_to_freg() {
    // fmove {float, 2.0} {fr,1}  -- the fload direction.
    let module = float_module(vec![instr(
        opcode("fmove", 96, 2),
        vec![DisasmOperand::Float(2.0), DisasmOperand::FloatReg(1)],
    )]);
    let dm = lower(&module, &make_bif_table()).expect("lower must succeed");
    let found = dm
        .instructions
        .iter()
        .find(|i| matches!(i, Instruction::FmoveToFReg { .. }))
        .expect("fmove-to-FR lowered");
    if let Instruction::FmoveToFReg { src, dst } = found {
        let expected = erly_etf::Term::Float(erly_etf::EtfFloat::try_from(2.0).unwrap());
        let Operand::Literal(value) = src else {
            panic!("fmove immediate source must remain a module value");
        };
        assert_eq!(portable_etf(&dm, value.as_ref()), Some(&expected));
        assert_eq!(*dst, FReg(1));
    }
}

#[test]
fn fmove_from_freg_lowers_to_fmove_from_freg() {
    // fmove {fr,0} {x,0}  -- the fstore direction.
    let module = float_module(vec![instr(
        opcode("fmove", 96, 2),
        vec![DisasmOperand::FloatReg(0), DisasmOperand::XReg(0)],
    )]);
    let dm = lower(&module, &make_bif_table()).expect("lower must succeed");
    let found = dm
        .instructions
        .iter()
        .find(|i| matches!(i, Instruction::FmoveFromFReg { .. }))
        .expect("fmove-from-FR lowered");
    if let Instruction::FmoveFromFReg { src, dst } = found {
        assert_eq!(*src, FReg(0));
        assert_eq!(*dst, Register::X(0));
    }
}

#[test]
fn float_arith_ops_lower_with_freg_operands() {
    let module = float_module(vec![
        instr(
            opcode("fadd", 98, 4),
            vec![
                DisasmOperand::Label(0),
                DisasmOperand::FloatReg(0),
                DisasmOperand::FloatReg(1),
                DisasmOperand::FloatReg(0),
            ],
        ),
        instr(
            opcode("fdiv", 101, 4),
            vec![
                DisasmOperand::Label(0),
                DisasmOperand::FloatReg(0),
                DisasmOperand::FloatReg(1),
                DisasmOperand::FloatReg(2),
            ],
        ),
        instr(
            opcode("fnegate", 102, 3),
            vec![
                DisasmOperand::Label(0),
                DisasmOperand::FloatReg(2),
                DisasmOperand::FloatReg(2),
            ],
        ),
    ]);
    let dm = lower(&module, &make_bif_table()).expect("lower must succeed");

    let fadd = dm
        .instructions
        .iter()
        .find(|i| matches!(i, Instruction::Fadd { .. }))
        .expect("fadd lowered");
    assert!(matches!(
        fadd,
        Instruction::Fadd {
            fail: Label::NO_FAIL,
            a: FReg(0),
            b: FReg(1),
            dst: FReg(0)
        }
    ));

    let fdiv = dm
        .instructions
        .iter()
        .find(|i| matches!(i, Instruction::Fdiv { .. }))
        .expect("fdiv lowered");
    assert!(matches!(
        fdiv,
        Instruction::Fdiv {
            fail: Label::NO_FAIL,
            a: FReg(0),
            b: FReg(1),
            dst: FReg(2)
        }
    ));

    let fneg = dm
        .instructions
        .iter()
        .find(|i| matches!(i, Instruction::Fnegate { .. }))
        .expect("fnegate lowered");
    assert!(matches!(
        fneg,
        Instruction::Fnegate {
            fail: Label::NO_FAIL,
            src: FReg(2),
            dst: FReg(2)
        }
    ));
}

#[test]
fn fmove_with_two_fregs_is_rejected() {
    // A miscompiled fmove with float registers on both sides has no valid
    // direction; lowering must reject it rather than silently pick one.
    let module = float_module(vec![instr(
        opcode("fmove", 96, 2),
        vec![DisasmOperand::FloatReg(0), DisasmOperand::FloatReg(1)],
    )]);
    let err = lower(&module, &make_bif_table()).expect_err("two-FR fmove must fail");
    assert!(matches!(err, IrError::OperandMismatch { .. }));
}

// ---------------------------------------------------------------------------
// bs_init_writable/0 -- zero-arity init for the writable-binary path. The
// opcode in `.beam` carries no operands; the IR variant likewise carries no
// fields. Pinning the wire shape here guards against accidentally landing a
// non-zero arity arm (the OTP genop arity is 0, opcode 133).
// ---------------------------------------------------------------------------
#[test]
fn bs_init_writable_lowers_to_zero_operand_variant() {
    use std::str::FromStr;

    let module = one_function_module(
        "m",
        "f",
        0,
        2,
        vec![
            instr(opcode("label", 1, 1), vec![DisasmOperand::U(1)]),
            instr(
                opcode("func_info", 2, 3),
                vec![
                    DisasmOperand::Atom(Some(Atom::from_str("m").unwrap())),
                    DisasmOperand::Atom(Some(Atom::from_str("f").unwrap())),
                    DisasmOperand::U(0),
                ],
            ),
            instr(opcode("label", 1, 1), vec![DisasmOperand::U(2)]),
            instr(opcode("bs_init_writable", 133, 0), vec![]),
            instr(opcode("return", 19, 0), vec![]),
        ],
    );

    let dm = lower(&module, &make_bif_table()).expect("lower must succeed");
    let found = dm
        .instructions
        .iter()
        .any(|i| matches!(i, Instruction::BsInitWritable));
    assert!(found, "BsInitWritable not emitted: {:?}", dm.instructions);
}

// ---------------------------------------------------------------------------
// bs_get_binary2/7 -- legacy binary extract. Two shapes worth pinning:
// fixed-size (Sz is an integer or register) and all-remaining (Sz is the
// atom `all`). The `size_all` flag is what the interpreter dispatches on,
// so getting the lowering split right is what keeps the runtime hot path
// from comparing against an interned atom.
// ---------------------------------------------------------------------------

fn bs_get_binary2_module(size_arg: DisasmOperand) -> dreamvm_loader::ModuleRepr {
    use std::str::FromStr;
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
                opcode("bs_get_binary2", 119, 7),
                vec![
                    DisasmOperand::Label(1), // Fail label = 1
                    DisasmOperand::XReg(0),  // Ms
                    DisasmOperand::U(2),     // Live
                    size_arg,                // Sz (varies per test)
                    DisasmOperand::U(8),     // Unit
                    DisasmOperand::U(0),     // Flags
                    DisasmOperand::XReg(1),  // Dst
                ],
            ),
            instr(opcode("return", 19, 0), vec![]),
        ],
    )
}

#[test]
fn bs_skip_bits2_lowers_with_fail_ms_size_unit() {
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
                opcode("bs_skip_bits2", 120, 5),
                vec![
                    DisasmOperand::Label(1), // Fail
                    DisasmOperand::XReg(0),  // Ms
                    DisasmOperand::U(3),     // Sz
                    DisasmOperand::U(8),     // Unit
                    DisasmOperand::U(0),     // Flags (ignored)
                ],
            ),
            instr(opcode("return", 19, 0), vec![]),
        ],
    );

    let dm = lower(&module, &make_bif_table()).expect("lower must succeed");
    let got = dm.instructions.iter().find_map(|i| match i {
        Instruction::BsSkipBits2 { unit, .. } => Some(*unit),
        _ => None,
    });
    assert_eq!(
        got,
        Some(8),
        "BsSkipBits2 emitted with unit carried through"
    );
}

#[test]
fn bs_get_binary2_fixed_size_lowers_with_size_all_false() {
    let module = bs_get_binary2_module(DisasmOperand::U(4));
    let dm = lower(&module, &make_bif_table()).expect("lower must succeed");
    let got = dm
        .instructions
        .iter()
        .find_map(|i| match i {
            Instruction::BsGetBinary2 {
                size_all,
                unit,
                dst,
                ..
            } => Some((*size_all, *unit, *dst)),
            _ => None,
        })
        .expect("BsGetBinary2 emitted");
    assert!(!got.0, "fixed-size must produce size_all=false");
    assert_eq!(got.1, 8, "unit carried unchanged");
    assert_eq!(got.2, Register::X(1), "dst carried unchanged");
}

#[test]
fn bs_get_float2_lowers_with_fail_ms_size_unit_flags_dst() {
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
                opcode("bs_get_float2", 118, 7),
                vec![
                    DisasmOperand::Label(1),
                    DisasmOperand::XReg(0),
                    DisasmOperand::U(2),    // Live
                    DisasmOperand::U(8),    // Sz = 8
                    DisasmOperand::U(8),    // Unit = 8 (-> 64 bits)
                    DisasmOperand::U(0x02), // Flags: little
                    DisasmOperand::XReg(1), // Dst
                ],
            ),
            instr(opcode("return", 19, 0), vec![]),
        ],
    );

    let dm = lower(&module, &make_bif_table()).expect("lower must succeed");
    let got = dm
        .instructions
        .iter()
        .find_map(|i| match i {
            Instruction::BsGetFloat2 {
                unit, flags, dst, ..
            } => Some((*unit, *flags, *dst)),
            _ => None,
        })
        .expect("BsGetFloat2 emitted");
    assert_eq!(got.0, 8, "unit carried unchanged");
    assert!(got.1.little, "little-endian flag carried");
    assert_eq!(got.2, Register::X(1), "dst carried unchanged");
}

#[test]
fn bs_get_binary2_size_all_atom_lowers_with_size_all_true() {
    use std::str::FromStr;
    let module = bs_get_binary2_module(DisasmOperand::Atom(Some(Atom::from_str("all").unwrap())));
    let dm = lower(&module, &make_bif_table()).expect("lower must succeed");
    let size_all = dm
        .instructions
        .iter()
        .find_map(|i| match i {
            Instruction::BsGetBinary2 { size_all, .. } => Some(*size_all),
            _ => None,
        })
        .expect("BsGetBinary2 emitted");
    assert!(size_all, "atom `all` must produce size_all=true");
}

// ---------------------------------------------------------------------------
// bs_get_utf8/5 -- the OTP genop is `Fail Ms Live Flags Dst`; the loader
// rewrites to `i_bs_get_utf8 Ms Fail Dst` (`ops.tab:1286`), dropping Live and
// Flags. Pin that DREAM lowers to the same three-operand shape and that the
// arity check is strict.
// ---------------------------------------------------------------------------

#[test]
fn bs_get_utf8_lowers_to_fail_ms_dst_triple() {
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
                opcode("bs_get_utf8", 138, 5),
                vec![
                    DisasmOperand::Label(1), // Fail
                    DisasmOperand::XReg(0),  // Ms
                    DisasmOperand::U(2),     // Live (dropped)
                    DisasmOperand::U(0),     // Flags (dropped)
                    DisasmOperand::XReg(1),  // Dst
                ],
            ),
            instr(opcode("return", 19, 0), vec![]),
        ],
    );

    let dm = lower(&module, &make_bif_table()).expect("lower must succeed");
    let got = dm
        .instructions
        .iter()
        .find_map(|i| match i {
            Instruction::BsGetUtf8 { fail, ms, dst } => Some((*fail, ms.clone(), *dst)),
            _ => None,
        })
        .expect("BsGetUtf8 emitted");
    assert_eq!(got.0, Label(1), "fail label carried through");
    assert_eq!(got.2, Register::X(1), "dst register carried through");
    // Ms operand is the X(0) register reference.
    assert!(
        matches!(got.1, Operand::Register(Register::X(0))),
        "ms operand must be X(0), got {:?}",
        got.1
    );
}

#[test]
fn bs_get_utf8_rejects_wrong_arity() {
    // The genop arity is 5; anything else is a miscompile and must fail at
    // lowering time rather than silently dropping operands.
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
                opcode("bs_get_utf8", 138, 3),
                vec![
                    DisasmOperand::Label(1),
                    DisasmOperand::XReg(0),
                    DisasmOperand::XReg(1),
                ],
            ),
            instr(opcode("return", 19, 0), vec![]),
        ],
    );

    let err = lower(&module, &make_bif_table()).expect_err("arity-3 bs_get_utf8 must be rejected");
    assert!(matches!(err, IrError::OperandMismatch { .. }));
}

// ---------------------------------------------------------------------------
// bs_get_utf16/5 -- same shape as get_utf8 except Flags is preserved (UTF-16
// carries an endianness choice). Pin both the BE default and the BSF_LITTLE
// flip lower correctly.
// ---------------------------------------------------------------------------

fn bs_get_utf16_module(flags_bits: u64) -> dreamvm_loader::ModuleRepr {
    use std::str::FromStr;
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
                opcode("bs_get_utf16", 140, 5),
                vec![
                    DisasmOperand::Label(1),      // Fail
                    DisasmOperand::XReg(0),       // Ms
                    DisasmOperand::U(2),          // Live (dropped)
                    DisasmOperand::U(flags_bits), // Flags
                    DisasmOperand::XReg(1),       // Dst
                ],
            ),
            instr(opcode("return", 19, 0), vec![]),
        ],
    )
}

#[test]
fn bs_get_utf16_default_flags_is_big_endian() {
    let module = bs_get_utf16_module(0);
    let dm = lower(&module, &make_bif_table()).expect("lower must succeed");
    let got = dm
        .instructions
        .iter()
        .find_map(|i| match i {
            Instruction::BsGetUtf16 { flags, dst, .. } => Some((*flags, *dst)),
            _ => None,
        })
        .expect("BsGetUtf16 emitted");
    assert!(!got.0.little, "default flags must be big-endian");
    assert_eq!(got.1, Register::X(1), "dst carried through");
}

#[test]
fn bs_get_utf16_little_flag_is_carried() {
    // BSF_LITTLE = 0x02 per erl_bits.h:461.
    let module = bs_get_utf16_module(0x02);
    let dm = lower(&module, &make_bif_table()).expect("lower must succeed");
    let little = dm
        .instructions
        .iter()
        .find_map(|i| match i {
            Instruction::BsGetUtf16 { flags, .. } => Some(flags.little),
            _ => None,
        })
        .expect("BsGetUtf16 emitted");
    assert!(little, "BSF_LITTLE must lower to flags.little = true");
}

// ---------------------------------------------------------------------------
// bs_get_utf32/5 -- same operand shape as get_utf16. Pin the read + validate
// fold (one IR variant, not the OTP two-step rewrite) and the flags carry.
// ---------------------------------------------------------------------------

fn bs_get_utf32_module(flags_bits: u64) -> dreamvm_loader::ModuleRepr {
    use std::str::FromStr;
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
                opcode("bs_get_utf32", 142, 5),
                vec![
                    DisasmOperand::Label(1),
                    DisasmOperand::XReg(0),
                    DisasmOperand::U(2),
                    DisasmOperand::U(flags_bits),
                    DisasmOperand::XReg(1),
                ],
            ),
            instr(opcode("return", 19, 0), vec![]),
        ],
    )
}

#[test]
fn bs_get_utf32_default_flags_is_big_endian() {
    let module = bs_get_utf32_module(0);
    let dm = lower(&module, &make_bif_table()).expect("lower must succeed");
    let got = dm
        .instructions
        .iter()
        .find_map(|i| match i {
            Instruction::BsGetUtf32 { flags, dst, .. } => Some((*flags, *dst)),
            _ => None,
        })
        .expect("BsGetUtf32 emitted");
    assert!(!got.0.little, "default flags must be big-endian");
    assert_eq!(got.1, Register::X(1), "dst carried through");
}

#[test]
fn bs_get_utf32_little_flag_is_carried() {
    let module = bs_get_utf32_module(0x02);
    let dm = lower(&module, &make_bif_table()).expect("lower must succeed");
    let little = dm
        .instructions
        .iter()
        .find_map(|i| match i {
            Instruction::BsGetUtf32 { flags, .. } => Some(flags.little),
            _ => None,
        })
        .expect("BsGetUtf32 emitted");
    assert!(little, "BSF_LITTLE must lower to flags.little = true");
}

// ---------------------------------------------------------------------------
// bs_skip_utf16/4 -- OTP operands: Fail Ms Unit Flags. Unit is dropped;
// Flags carries the endianness choice. No Dst (skip, not get). Pin both
// the BE default and the BSF_LITTLE flip.
// ---------------------------------------------------------------------------

fn bs_skip_utf16_module(flags_bits: u64) -> dreamvm_loader::ModuleRepr {
    use std::str::FromStr;
    one_function_module(
        "m",
        "f",
        1,
        1,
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
                opcode("bs_skip_utf16", 141, 4),
                vec![
                    DisasmOperand::Label(1),      // Fail
                    DisasmOperand::XReg(0),       // Ms
                    DisasmOperand::U(8),          // Unit (always 8 for UTF-16; dropped)
                    DisasmOperand::U(flags_bits), // Flags
                ],
            ),
            instr(opcode("return", 19, 0), vec![]),
        ],
    )
}

#[test]
fn bs_skip_utf16_default_flags_is_big_endian() {
    let module = bs_skip_utf16_module(0);
    let dm = lower(&module, &make_bif_table()).expect("lower must succeed");
    let flags = dm
        .instructions
        .iter()
        .find_map(|i| match i {
            Instruction::BsSkipUtf16 { flags, .. } => Some(*flags),
            _ => None,
        })
        .expect("BsSkipUtf16 emitted");
    assert!(!flags.little, "default flags must be big-endian");
}

#[test]
fn bs_skip_utf16_little_flag_is_carried() {
    // BSF_LITTLE = 0x02 per erl_bits.h:461.
    let module = bs_skip_utf16_module(0x02);
    let dm = lower(&module, &make_bif_table()).expect("lower must succeed");
    let little = dm
        .instructions
        .iter()
        .find_map(|i| match i {
            Instruction::BsSkipUtf16 { flags, .. } => Some(flags.little),
            _ => None,
        })
        .expect("BsSkipUtf16 emitted");
    assert!(little, "BSF_LITTLE must lower to flags.little = true");
}

// ---------------------------------------------------------------------------
// bs_skip_utf32/4 -- OTP operands: Fail Ms Live Flags. Live is the GC hint
// (dropped); Flags carries the endianness choice. No Dst (skip, not get).
// ---------------------------------------------------------------------------

fn bs_skip_utf32_module(flags_bits: u64) -> dreamvm_loader::ModuleRepr {
    use std::str::FromStr;
    one_function_module(
        "m",
        "f",
        1,
        1,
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
                opcode("bs_skip_utf32", 143, 4),
                vec![
                    DisasmOperand::Label(1),      // Fail
                    DisasmOperand::XReg(0),       // Ms
                    DisasmOperand::U(1),          // Live (GC hint; dropped)
                    DisasmOperand::U(flags_bits), // Flags
                ],
            ),
            instr(opcode("return", 19, 0), vec![]),
        ],
    )
}

#[test]
fn bs_skip_utf32_default_flags_is_big_endian() {
    let module = bs_skip_utf32_module(0);
    let dm = lower(&module, &make_bif_table()).expect("lower must succeed");
    let flags = dm
        .instructions
        .iter()
        .find_map(|i| match i {
            Instruction::BsSkipUtf32 { flags, .. } => Some(*flags),
            _ => None,
        })
        .expect("BsSkipUtf32 emitted");
    assert!(!flags.little, "default flags must be big-endian");
}

#[test]
fn bs_skip_utf32_little_flag_is_carried() {
    let module = bs_skip_utf32_module(0x02);
    let dm = lower(&module, &make_bif_table()).expect("lower must succeed");
    let little = dm
        .instructions
        .iter()
        .find_map(|i| match i {
            Instruction::BsSkipUtf32 { flags, .. } => Some(flags.little),
            _ => None,
        })
        .expect("BsSkipUtf32 emitted");
    assert!(little, "BSF_LITTLE must lower to flags.little = true");
}

#[test]
fn bs_init_writable_rejects_extra_operand() {
    // A miscompiled bs_init_writable carrying an operand must be rejected --
    // the genop arity is zero. Catch the regression at lowering time.
    use std::str::FromStr;

    let module = one_function_module(
        "m",
        "f",
        0,
        2,
        vec![
            instr(opcode("label", 1, 1), vec![DisasmOperand::U(1)]),
            instr(
                opcode("func_info", 2, 3),
                vec![
                    DisasmOperand::Atom(Some(Atom::from_str("m").unwrap())),
                    DisasmOperand::Atom(Some(Atom::from_str("f").unwrap())),
                    DisasmOperand::U(0),
                ],
            ),
            instr(opcode("label", 1, 1), vec![DisasmOperand::U(2)]),
            instr(
                opcode("bs_init_writable", 133, 0),
                vec![DisasmOperand::U(7)],
            ),
            instr(opcode("return", 19, 0), vec![]),
        ],
    );

    let err = lower(&module, &make_bif_table()).expect_err("extra operand must be rejected");
    assert!(matches!(err, IrError::OperandMismatch { .. }));
}

// ---------------------------------------------------------------------------
// function_at_ip -- off-by-one regression at function boundaries.
// ---------------------------------------------------------------------------

/// Two adjacent functions A/0 and B/0 laid out in the lowered IR as:
///
/// ```text
/// ip 0: Line                                  -- A's preamble
/// ip 1: FuncInfo { module, function: A, arity: 0 }
/// ip 2: Label { n: 1 }                        -- A's entry
/// ip 3: Return                                -- A's body
/// ip 4: Line                                  -- B's preamble
/// ip 5: FuncInfo { module, function: B, arity: 0 }
/// ip 6: Label { n: 2 }                        -- B's entry
/// ip 7: Return                                -- B's body
/// ```
///
/// `label_offsets[A.entry] = 2`, `label_offsets[B.entry] = 6`. The
/// `largest-entry-label <= ip` heuristic on its own would return A for
/// `ip = 5` (since 2 <= 5 but 6 > 5), but `ip = 5` IS B's FuncInfo
/// opcode -- that opcode is BY CONSTRUCTION the marker for B, not A.
/// The fix recognises the FuncInfo at `ip` directly and resolves through
/// its operand.
#[test]
fn function_at_ip_uses_funcinfo_operand_at_function_boundary() {
    use dreamvm_ir::{DreamModule, FunctionIr, Instruction, Label};

    let (atom_image, loci) = test_atom_image(&["m", "a", "b"]);
    let mod_atom = loci[0];
    let a_atom = loci[1];
    let b_atom = loci[2];

    let instructions = vec![
        Instruction::Line { index: 0 }, // ip 0
        Instruction::FuncInfo {
            module: mod_atom,
            function: a_atom,
            arity: 0,
        }, // ip 1
        Instruction::Label { n: 1 },    // ip 2
        Instruction::Return,            // ip 3
        Instruction::Line { index: 1 }, // ip 4
        Instruction::FuncInfo {
            module: mod_atom,
            function: b_atom,
            arity: 0,
        }, // ip 5  <-- B's FuncInfo
        Instruction::Label { n: 2 },    // ip 6
        Instruction::Return,            // ip 7
    ];
    let mut label_offsets = dreamvm_ir::LabelOffsets::new();
    label_offsets.insert(Label(1), 2);
    label_offsets.insert(Label(2), 6);

    let functions = vec![
        FunctionIr {
            name: a_atom,
            arity: 0,
            entry: Label(1),
        },
        FunctionIr {
            name: b_atom,
            arity: 0,
            entry: Label(2),
        },
    ];

    let module =
        DreamModule::with_defaults(atom_image, mod_atom, functions, instructions, label_offsets);

    // Inside A's body: largest-entry-label heuristic agrees -- IP 3 is A.
    let inside_a = module.function_at_ip(3).expect("ip 3 resolves");
    assert_eq!(inside_a.name, a_atom, "ip 3 must be inside A");

    // The pivot: ip 5 is B's FuncInfo opcode. The largest-entry-label
    // heuristic returns A (entry 2 is the largest <= 5; B's entry 6 is
    // not <= 5). The FuncInfo fast path overrides that with B.
    let at_b_funcinfo = module.function_at_ip(5).expect("ip 5 resolves");
    assert_eq!(
        at_b_funcinfo.name, b_atom,
        "ip 5 IS B's FuncInfo opcode -- must report B, not A (pre-fix \
         would return A via largest-entry-label-<= 5 heuristic)"
    );

    // Inside B's body: both paths agree -- IP 7 is B.
    let inside_b = module.function_at_ip(7).expect("ip 7 resolves");
    assert_eq!(inside_b.name, b_atom, "ip 7 must be inside B");
}
