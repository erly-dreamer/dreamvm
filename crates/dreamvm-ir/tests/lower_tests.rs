//! Integration tests for `dreamvm-ir` lowering.
//!
//! Covers:
//!   - Constructed-input tests: per-operand and per-opcode lowering.
//!   - Real-fixture tests over the committed `.beam` corpus, with focused
//!     structural assertions.
//!   - OTP system module lowering: user_drv.beam (opcode 139 bs_skip_utf8).
//!   - Golden snapshot: factorial IR matches `tests/fixtures/factorial_ir.snap`.

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::{
    AnalysisError, BsFieldFlags, BsMatchCommand, BsMatchProofGap, BsMatchRemainingProof,
    BsStartMode, CallTarget, ControlFlowEdgeKind, DreamModule, ExtFunc, FReg, FactBound,
    FloatRegisterClobber, FrameState, FrameTransfer, HandlerEffect, HandlerKind, HeapEffect,
    HeapValueKind, Instruction, InstructionFlow, InstructionOffset, InstructionReachability,
    InstructionSubsite, InternalSiteProofGap, IrError, Label, LivenessInput, MailboxEffect,
    ModuleAtomIndex, ModuleValue, Operand, OperandRole, PortableModuleAtomImage,
    PortableModuleTermRef, RaiseEffect, Register, ResumeKind, RuntimeCallKind, SemanticEffect,
    SemanticEffectKind, StatepointReason, StatepointRoots, TypeFactKind, UnresolvedOutcomeProof,
    XRegisterClobber, encode_relocatable_module, lower,
};
use dreamvm_loader::{Opcode, Operand as DisasmOperand, parse_beam};
use dreamvm_term::BifResolver;
use erly_beam_disasm::Instruction as DisasmInstruction;
use erly_symbols::Atom;

fn portable_etf<'a>(module: &'a DreamModule, value: &ModuleValue) -> Option<&'a erly_etf::Term> {
    let ModuleValue::Image(index) = value else {
        return None;
    };
    match module.literal_image.get(*index)? {
        PortableModuleTermRef::Etf(term) => Some(term),
        PortableModuleTermRef::LocalFun(_) => None,
    }
}

fn etf_bigint(value: num_bigint::BigInt) -> erly_etf::Term {
    let (sign, digits) = value.to_bytes_le();
    let sign = match sign {
        num_bigint::Sign::Minus => erly_etf::Sign::Negative,
        num_bigint::Sign::NoSign | num_bigint::Sign::Plus => erly_etf::Sign::Positive,
    };
    erly_etf::Term::BigInt(erly_etf::BigInt { sign, digits })
}

fn make_bif_table() -> BifTable {
    BifTable::new()
}

fn test_atom_image(names: &[&str]) -> (PortableModuleAtomImage, Vec<ModuleAtomIndex>) {
    let atoms = names
        .iter()
        .map(|name| Atom::from_utf8(name.as_bytes()).expect("valid test atom"))
        .collect::<Vec<_>>();
    let image = PortableModuleAtomImage::new(atoms.clone()).expect("unique test atom image");
    let loci = atoms
        .iter()
        .map(|atom| image.locus_of(atom).expect("test atom locus"))
        .collect();
    (image, loci)
}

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

// ---------------------------------------------------------------------------
// Helper: build a minimal ModuleRepr shell for constructed-input tests.
//
// The lowering pass only uses `module.functions`; we build a shell whose
// `functions` field contains the one function we want to test.
// ---------------------------------------------------------------------------

fn one_function_module(
    module_name: &str,
    func_name: &str,
    arity: u32,
    entry: u32,
    instructions: Vec<DisasmInstruction>,
) -> dreamvm_loader::ModuleRepr {
    use erly_beam_disasm::Function;
    use std::str::FromStr;

    dreamvm_loader::ModuleRepr {
        source_identity: dreamvm_loader::BeamSourceIdentity::Synthetic,
        name: Atom::from_str(module_name).unwrap(),
        atoms: vec![
            Atom::from_str(module_name).unwrap(),
            Atom::from_str(func_name).unwrap(),
        ],
        exports: vec![],
        imports: vec![],
        locals: vec![],
        functions: vec![Function {
            name: Atom::from_str(func_name).unwrap(),
            arity,
            entry,
            instructions,
        }],
        lambdas: vec![],
        type_chunk_version: None,
        literal_image: dreamvm_loader::PortableModuleLiteralImage::new(Vec::new()),
        line_table: None,
        attributes: None,
        compile_info: None,
        md5: [0u8; 16],
        records: vec![],
    }
}

// ---------------------------------------------------------------------------
// Helper: build a minimal Opcode for constructing DisasmInstruction.
// ---------------------------------------------------------------------------

fn opcode(name: &'static str, num: u8, arity: u8) -> Opcode {
    Opcode {
        num,
        name,
        arity,
        deprecated: false,
    }
}

fn instr(op: Opcode, args: Vec<DisasmOperand>) -> DisasmInstruction {
    DisasmInstruction {
        op,
        args,
        location: None,
    }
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

// ---------------------------------------------------------------------------
// Real fixture: all five fixtures lower without error
// ---------------------------------------------------------------------------

#[test]
fn all_five_fixtures_lower_without_error() {
    let fixtures = ["factorial", "arith", "compare", "exceptions", "guards"];
    for &name in &fixtures {
        let bytes = dreamvm_test_fixtures::fixture_bytes(name);
        let module =
            parse_beam(bytes).unwrap_or_else(|e| panic!("{name}.beam must parse cleanly: {e}"));
        lower(&module, &make_bif_table())
            .unwrap_or_else(|e| panic!("{name}.beam must lower without error: {e:?}"));
    }
}

// ---------------------------------------------------------------------------
// Real fixture: `module_info(exports)` ordering matches C BEAM
// ---------------------------------------------------------------------------

/// `erlang:get_module_info(M, exports)` must return the exported functions in
/// function-definition (code/funtab) order, NOT raw ExpT-chunk order.
///
/// OTP's `exported_from_module` (erl_bif_info.c) walks the runtime export
/// table built alongside the funtab, so the observable order is the source
/// order -- identical to `module_info(functions)` for the exported subset.
/// The on-disk ExpT chunk is in atom-index order, which is neither source
/// order nor a name sort. Echoing the chunk order diverged from C BEAM and
/// broke eunit, whose `eunit_autoexport` discovers `_test` functions in
/// `module_info(exports)` order -- so the divergence reordered (and, with a
/// `{timeout, _}` test present, silently dropped) test results.
///
/// `exceptions.beam` is a faithful oracle: its source declares
/// `raise_error/1, raise_throw/1, raise_exit/1, divide/2, raise_error_with_args/0`,
/// whose committed ExpT chunk is in a different (atom-index) order. C BEAM's
/// `exceptions:module_info(exports)` on the same bytes returns source order
/// plus the compiler-appended `module_info/{0,1}`.
#[test]
fn module_info_exports_in_funtab_order_matches_c_beam() {
    let bytes = dreamvm_test_fixtures::fixture_bytes("exceptions");
    let module = parse_beam(bytes).unwrap();
    let dm = lower(&module, &make_bif_table()).unwrap();

    let got: Vec<(String, u32)> = dm
        .metadata
        .exports
        .iter()
        .map(|(idx, arity)| (dm.atom(*idx).unwrap().to_string(), *arity))
        .collect();

    // The exact order C BEAM (OTP 29.0.5) returns from
    // `exceptions:module_info(exports)` against these committed bytes.
    let expected = vec![
        ("raise_error".to_string(), 1),
        ("raise_throw".to_string(), 1),
        ("raise_exit".to_string(), 1),
        ("divide".to_string(), 2),
        ("raise_error_with_args".to_string(), 0),
        ("module_info".to_string(), 0),
        ("module_info".to_string(), 1),
    ];

    assert_eq!(
        got, expected,
        "module_info(exports) must be in C-BEAM funtab order, not ExpT-chunk order"
    );
}

// ---------------------------------------------------------------------------
// Real fixture: factorial structural assertions
// ---------------------------------------------------------------------------

#[test]
fn factorial_dream_module_has_three_functions() {
    // OTP always appends module_info/0 and module_info/1.
    let bytes = dreamvm_test_fixtures::fixture_bytes("factorial");
    let module = parse_beam(bytes).unwrap();
    let dm = lower(&module, &make_bif_table()).unwrap();

    assert_eq!(
        dm.functions.len(),
        3,
        "factorial module must have 3 functions (fact/1, module_info/0, module_info/1), got {:?}",
        dm.functions.iter().map(|f| f.arity).collect::<Vec<_>>()
    );
}

#[test]
fn factorial_function_ir_for_fact_1() {
    let bytes = dreamvm_test_fixtures::fixture_bytes("factorial");
    let module = parse_beam(bytes).unwrap();
    let dm = lower(&module, &make_bif_table()).unwrap();

    let fact = "fact".parse::<Atom>().unwrap();
    let fact_fn = dm
        .functions
        .iter()
        .find(|f| dm.atom(f.name) == Some(&fact) && f.arity == 1)
        .expect("must find fact/1 in FunctionIr list");

    // Entry label must be in the label_offsets map.
    assert!(
        dm.label_offsets.contains_key(&fact_fn.entry),
        "fact/1 entry label {:?} must be in label_offsets",
        fact_fn.entry
    );
}

#[test]
fn factorial_instruction_stream_starts_with_func_info() {
    let bytes = dreamvm_test_fixtures::fixture_bytes("factorial");
    let module = parse_beam(bytes).unwrap();
    let dm = lower(&module, &make_bif_table()).unwrap();

    // The very first non-Label instruction in the flat stream must be a
    // Label (label 1), then FuncInfo.
    let first_func_info = dm
        .instructions
        .iter()
        .find(|i| matches!(i, Instruction::FuncInfo { .. }))
        .expect("must find at least one FuncInfo");

    assert!(
        matches!(first_func_info, Instruction::FuncInfo { .. }),
        "first FuncInfo must be present"
    );
}

#[test]
fn factorial_contains_is_eq_exact_for_zero_case() {
    let bytes = dreamvm_test_fixtures::fixture_bytes("factorial");
    let module = parse_beam(bytes).unwrap();
    let dm = lower(&module, &make_bif_table()).unwrap();

    let found = dm.instructions.iter().any(|i| {
        matches!(
            i,
            Instruction::IsEqExact {
                b: Operand::Literal(t),
                ..
            }
            if matches!(t.as_ref(), ModuleValue::Small(0))
        )
    });

    assert!(
        found,
        "factorial IR must contain IsEqExact with Integer(0) for the fact(0) base case"
    );
}

#[test]
fn factorial_contains_gc_bif2_for_multiplication() {
    let bytes = dreamvm_test_fixtures::fixture_bytes("factorial");
    let module = parse_beam(bytes).unwrap();
    let dm = lower(&module, &make_bif_table()).unwrap();

    let found = dm
        .instructions
        .iter()
        .any(|i| matches!(i, Instruction::GcBif2 { .. }));
    assert!(
        found,
        "factorial IR must contain at least one GcBif2 (for * and -)"
    );
}

#[test]
fn factorial_contains_call_for_recursion() {
    let bytes = dreamvm_test_fixtures::fixture_bytes("factorial");
    let module = parse_beam(bytes).unwrap();
    let dm = lower(&module, &make_bif_table()).unwrap();

    let found = dm
        .instructions
        .iter()
        .any(|i| matches!(i, Instruction::Call { .. }));
    assert!(
        found,
        "factorial IR must contain a Call instruction for the recursive call"
    );
}

#[test]
fn factorial_contains_return() {
    let bytes = dreamvm_test_fixtures::fixture_bytes("factorial");
    let module = parse_beam(bytes).unwrap();
    let dm = lower(&module, &make_bif_table()).unwrap();

    let found = dm
        .instructions
        .iter()
        .any(|i| matches!(i, Instruction::Return));
    assert!(found, "factorial IR must contain Return");
}

#[test]
fn factorial_module_name_atom_is_correct() {
    let bytes = dreamvm_test_fixtures::fixture_bytes("factorial");
    let module = parse_beam(bytes).unwrap();
    let dm = lower(&module, &make_bif_table()).unwrap();

    assert_eq!(
        dm.module_name().as_str(),
        "factorial",
        "DreamModule name must be the 'factorial' atom"
    );
}

#[test]
fn factorial_dream_module_is_debug_printable() {
    // Satisfies the DoD requirement: DreamModule derives Debug and the
    // lowered module can be round-tripped through Debug without panicking.
    let bytes = dreamvm_test_fixtures::fixture_bytes("factorial");
    let module = parse_beam(bytes).unwrap();
    let dm = lower(&module, &make_bif_table()).unwrap();

    let dbg = format!("{dm:?}");
    assert!(
        !dbg.is_empty(),
        "DreamModule Debug output must be non-empty"
    );
    // Spot-check: the debug output should mention the module type.
    assert!(
        dbg.contains("DreamModule"),
        "Debug output must contain 'DreamModule'"
    );
}

#[test]
fn factorial_instruction_count_is_known_value() {
    // Pins the exact instruction count so any decode regression is immediately
    // visible. If the fixture is regenerated and the count changes, update this.
    //
    // Count derived from the dump output:
    //   fact/1: label, line, func_info, label, is_eq_exact, move, return,
    //           label, is_integer, is_ge, line, gc_bif2, allocate, move, move,
    //           call, gc_bif2, deallocate, return  (19 instructions)
    //   module_info/0: label, line, func_info, label, move, call_ext_only  (6)
    //   module_info/1: label, line, func_info, label, move, move, call_ext_only (7)
    //   Total: 32

    let bytes = dreamvm_test_fixtures::fixture_bytes("factorial");
    let module = parse_beam(bytes).unwrap();
    let dm = lower(&module, &make_bif_table()).unwrap();

    assert_eq!(
        dm.instructions.len(),
        32,
        "factorial.beam must lower to exactly 32 instructions; got {}",
        dm.instructions.len()
    );
}

// ---------------------------------------------------------------------------
// Golden snapshot: factorial IR matches committed snapshot
// ---------------------------------------------------------------------------
//
// The snapshot file is at tests/fixtures/factorial_ir.snap. It is generated
// by running the test with DREAMVM_UPDATE_SNAPSHOT=1 and committed. If the
// snapshot does not exist yet this test generates it.
//
// The snapshot uses atom names instead of process-wide packed indices. Names
// are the identity; registry allocation order is an implementation detail.

/// Render a `DreamModule` as a stable, process-independent snapshot string.
///
/// Renders atoms as `atom("name")` instead of module-relative loci, whose
/// image identity is deliberately process-local.
///
/// `BifRef` operands are rendered as `M:F/A` rather than the raw registry
/// index. The index shifts every time a new entry is inserted in the middle
/// of `BIF_REGISTRY`; pinning by index would invalidate the snapshot on
/// every BIF addition. The name is stable across registry layout changes.
fn stable_snapshot(dm: &DreamModule, table: &AtomTable, bifs: &BifTable) -> String {
    use dreamvm_ir::{Instruction, Label, Operand, Register};
    use std::fmt::Write as _;

    fn atom_str(idx: ModuleAtomIndex, module: &DreamModule) -> String {
        format!("atom({:?})", module.atom(idx).unwrap().as_str())
    }

    fn bif_name(bif: dreamvm_term::BifRef, bifs: &BifTable) -> String {
        // An unresolvable BifRef in the lowered IR is a real bug: the
        // dispatch loop would crash on first call. Surface it loudly at
        // snapshot time rather than silently emitting `bif#<N>` into the
        // golden file, where it would either land as the new expected
        // value (if the snapshot is regenerated) or trip the equality
        // check with a confusing diff.
        bifs.entry_view(bif).map_or_else(
            || {
                panic!(
                    "BifRef #{} not in BifTable -- corrupt IR or stale snapshot",
                    bif.index()
                )
            },
            |e| format!("{}:{}/{}", e.module, e.function, e.arity),
        )
    }

    fn operand_str(op: &Operand, module: &DreamModule, table: &AtomTable) -> String {
        match op {
            Operand::Register(Register::X(n)) => format!("X({n})"),
            Operand::Register(Register::Y(n)) => format!("Y({n})"),
            Operand::Literal(value) => {
                format!("lit({})", module_value_str(value.as_ref(), module, table))
            }
        }
    }

    fn module_value_str(value: &ModuleValue, module: &DreamModule, table: &AtomTable) -> String {
        match value {
            ModuleValue::Small(value) => value.to_string(),
            ModuleValue::Atom(atom) => atom_str(*atom, module),
            ModuleValue::Nil => "nil".to_owned(),
            ModuleValue::Image(index) => match module.literal_image.get(*index) {
                Some(PortableModuleTermRef::Etf(term)) => etf_str(term, table),
                Some(PortableModuleTermRef::LocalFun(fun)) => format!(
                    "local_fun({}:{}/{})",
                    fun.module.as_str(),
                    fun.function.as_str(),
                    fun.arity
                ),
                None => "<invalid-image-index>".to_owned(),
            },
        }
    }

    fn etf_str(term: &erly_etf::Term, _table: &AtomTable) -> String {
        match term {
            erly_etf::Term::SmallInteger(value) => value.to_string(),
            erly_etf::Term::Integer(value) => value.to_string(),
            erly_etf::Term::Float(value) => value.value().to_string(),
            erly_etf::Term::Atom(atom) => format!("atom({:?})", atom.as_str()),
            erly_etf::Term::Nil => "nil".to_owned(),
            erly_etf::Term::List { .. } => "cons(...)".to_owned(),
            erly_etf::Term::Tuple(elements) => {
                let inner: Vec<_> = elements.iter().map(|term| etf_str(term, _table)).collect();
                format!("{{{}}}", inner.join(", "))
            }
            erly_etf::Term::Binary(bytes) => format!("bin({} bytes)", bytes.len()),
            _ => "?".to_owned(),
        }
    }

    fn reg_str(r: &Register) -> String {
        match r {
            Register::X(n) => format!("X({n})"),
            Register::Y(n) => format!("Y({n})"),
        }
    }

    fn label_str(l: &Label) -> String {
        format!("L{}", l.0)
    }

    fn ext_func_str(ef: &dreamvm_ir::ExtFunc, module: &DreamModule) -> String {
        format!(
            "{}/{}/{}",
            atom_str(ef.module, module),
            atom_str(ef.function, module),
            ef.arity
        )
    }

    let mut out = String::new();

    let _ = writeln!(out, "module: {}", atom_str(dm.name, dm));
    let _ = writeln!(out, "functions ({}):", dm.functions.len());
    for f in &dm.functions {
        let _ = writeln!(
            out,
            "  {}/{} entry={}",
            atom_str(f.name, dm),
            f.arity,
            label_str(&f.entry)
        );
    }

    let _ = writeln!(out, "instructions ({}):", dm.instructions.len());
    for (i, instr) in dm.instructions.iter().enumerate() {
        let s = match instr {
            Instruction::Label { n } => format!("label L{n}"),
            Instruction::Line { index } => format!("line {index}"),
            Instruction::FuncInfo {
                module,
                function,
                arity,
            } => {
                format!(
                    "func_info {}/{}/{}",
                    atom_str(*module, dm),
                    atom_str(*function, dm),
                    arity
                )
            }
            Instruction::Return => "return".to_string(),
            Instruction::Move { src, dst } => {
                format!("move {} -> {}", operand_str(src, dm, table), reg_str(dst))
            }
            Instruction::Allocate { stack_need, live } => {
                format!("allocate stack_need={stack_need} live={live}")
            }
            Instruction::Deallocate { n } => format!("deallocate {n}"),
            Instruction::Call { arity, label } => {
                format!("call arity={arity} {}", label_str(label))
            }
            Instruction::CallOnly { arity, label } => {
                format!("call_only arity={arity} {}", label_str(label))
            }
            Instruction::CallExt { arity, dest } => {
                format!("call_ext arity={arity} {}", ext_func_str(dest, dm))
            }
            Instruction::CallExtOnly { arity, dest } => {
                format!("call_ext_only arity={arity} {}", ext_func_str(dest, dm))
            }
            Instruction::IsEqExact { fail, a, b } => {
                format!(
                    "is_eq_exact fail={} {} {}",
                    label_str(fail),
                    operand_str(a, dm, table),
                    operand_str(b, dm, table)
                )
            }
            Instruction::IsGe { fail, a, b } => {
                format!(
                    "is_ge fail={} {} {}",
                    label_str(fail),
                    operand_str(a, dm, table),
                    operand_str(b, dm, table)
                )
            }
            Instruction::IsInteger { fail, src } => {
                format!(
                    "is_integer fail={} {}",
                    label_str(fail),
                    operand_str(src, dm, table)
                )
            }
            Instruction::IsAtom { fail, src } => {
                format!(
                    "is_atom fail={} {}",
                    label_str(fail),
                    operand_str(src, dm, table)
                )
            }
            Instruction::GcBif2 {
                fail,
                live,
                bif,
                a,
                b,
                dst,
            } => {
                format!(
                    "gc_bif2 fail={} live={} bif={} {} {} -> {}",
                    label_str(fail),
                    live,
                    bif_name(*bif, bifs),
                    operand_str(a, dm, table),
                    operand_str(b, dm, table),
                    reg_str(dst)
                )
            }
            Instruction::GcBif1 {
                fail,
                live,
                bif,
                a,
                dst,
            } => {
                format!(
                    "gc_bif1 fail={} live={} bif={} {} -> {}",
                    label_str(fail),
                    live,
                    bif_name(*bif, bifs),
                    operand_str(a, dm, table),
                    reg_str(dst)
                )
            }
            Instruction::Bif2 {
                fail,
                bif,
                a,
                b,
                dst,
            } => {
                format!(
                    "bif2 fail={} bif={} {} {} -> {}",
                    label_str(fail),
                    bif_name(*bif, bifs),
                    operand_str(a, dm, table),
                    operand_str(b, dm, table),
                    reg_str(dst)
                )
            }
            Instruction::Bif1 { fail, bif, a, dst } => {
                format!(
                    "bif1 fail={} bif={} {} -> {}",
                    label_str(fail),
                    bif_name(*bif, bifs),
                    operand_str(a, dm, table),
                    reg_str(dst)
                )
            }
            Instruction::SelectVal { src, fail, cases } => {
                let cases_str: Vec<_> = cases
                    .iter()
                    .map(|(value, label)| {
                        format!(
                            "{}=>{}",
                            module_value_str(value, dm, table),
                            label_str(label)
                        )
                    })
                    .collect();
                format!(
                    "select_val {} fail={} [{}]",
                    operand_str(src, dm, table),
                    label_str(fail),
                    cases_str.join(", ")
                )
            }
            // v0.2 process-model IR variants: stringify generically; the
            // existing v0.1 lower-test corpus doesn't exercise them.
            _ => format!("{:?}", instr),
        };
        let _ = writeln!(out, "  {i:>3}: {s}");
    }

    let mut offsets: Vec<(u32, usize)> =
        dm.label_offsets.iter().map(|(l, off)| (l.0, off)).collect();
    offsets.sort();
    let _ = writeln!(out, "label_offsets ({}):", offsets.len());
    for (l, off) in offsets {
        let _ = writeln!(out, "  L{l} -> {off}");
    }

    out
}

#[test]
fn factorial_ir_matches_golden_snapshot() {
    use std::path::PathBuf;

    let table = AtomTable::default();
    let bif_table = make_bif_table();
    let bytes = dreamvm_test_fixtures::fixture_bytes("factorial");
    let module = parse_beam(bytes).unwrap();
    let dm = lower(&module, &bif_table).unwrap();

    let snapshot = stable_snapshot(&dm, &table, &bif_table);

    let fixture_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures");
    let snap_path = fixture_dir.join("factorial_ir.snap");

    // Regeneration is opt-in via DREAMVM_UPDATE_SNAPSHOT. A missing committed
    // snapshot is a real regression (e.g. an accidental deletion), so it must
    // fail the gate rather than silently rewrite itself into a fresh pass.
    if std::env::var("DREAMVM_UPDATE_SNAPSHOT").is_ok() {
        std::fs::create_dir_all(&fixture_dir).expect("create fixtures dir");
        std::fs::write(&snap_path, &snapshot).expect("write snapshot");
        return;
    }

    let stored = std::fs::read_to_string(&snap_path).expect(
        "committed golden snapshot factorial_ir.snap is missing; \
         run with DREAMVM_UPDATE_SNAPSHOT=1 to regenerate it",
    );
    assert_eq!(
        snapshot, stored,
        "factorial IR snapshot mismatch; run with DREAMVM_UPDATE_SNAPSHOT=1 to regenerate"
    );
}

// ---------------------------------------------------------------------------
// Loader -> DreamModule.metadata integration
//
// The unit tests for `module_info_answer` (in dreamvm-interp) construct
// `ModuleMetadata` by hand, so they don't exercise the loader-side path
// that lifts `.beam` chunks (Attr, CInf, MD5, ExpT) into the lowered IR.
// If `convert_etf_to_term` mis-handled an Attr variant, or `lower()`
// dropped a field on the floor, those unit tests would not notice.
//
// This test lowers a real `.beam` fixture and verifies the metadata
// fields are populated through the loader path. Coverage is necessarily
// shape-only (factorial.erl has no `-vsn` / `-export_type` / etc.
// attributes beyond the defaults the compiler injects), but a future
// fixture with richer attributes can extend it.
// ---------------------------------------------------------------------------

#[test]
fn lower_populates_metadata_from_real_beam_fixture() {
    let bytes = dreamvm_test_fixtures::fixture_bytes("factorial");
    let module = parse_beam(bytes).unwrap();
    let dm = lower(&module, &make_bif_table()).unwrap();

    assert_eq!(
        dm.metadata.source_identity, module.source_identity,
        "lowering must preserve exact raw BEAM identity verbatim",
    );
    assert!(matches!(
        dm.metadata.source_identity,
        dreamvm_loader::BeamSourceIdentity::RawBeam(_)
    ));

    // This pinned fixture happens to have a non-zero digest. Raw BEAM input
    // may legitimately have an all-zero digest, which lowering preserves.
    assert_ne!(
        dm.metadata.md5, [0u8; 16],
        "the pinned factorial fixture has a non-zero digest"
    );
    assert_eq!(
        dm.metadata.md5, module.md5,
        "DreamModule.metadata.md5 must equal ModuleRepr.md5 verbatim",
    );

    let synthetic = DreamModule::with_defaults(
        dm.atom_image.clone(),
        dm.name,
        Vec::new(),
        Vec::new(),
        dreamvm_ir::LabelOffsets::new(),
    );
    assert_eq!(
        synthetic.metadata.source_identity,
        dreamvm_loader::BeamSourceIdentity::Synthetic,
        "hand-built modules must not invent a raw BEAM digest",
    );

    // compile_info: every OTP-compiled module has a CInf chunk. The
    // lowered Term is whatever shape the compiler emitted -- typically
    // a list of `{Key, Value}` tuples -- so we don't pin the value, but
    // it must NOT be None (which would indicate the loader's chunk-decode
    // bailed silently) and it must NOT be `Nil` (an empty proplist is
    // an OTP-faithful answer for a stripped `.beam`, which our fixture
    // is not).
    let compile = dm
        .metadata
        .compile
        .as_ref()
        .expect("real .beam fixtures must populate metadata.compile from CInf");
    assert!(
        !matches!(
            dm.literal_image.get(*compile),
            Some(PortableModuleTermRef::Etf(erly_etf::Term::Nil))
        ),
        "factorial.beam is not stripped; metadata.compile must be a non-empty list",
    );

    // exports: at least the auto-generated `module_info/{0,1}` plus
    // any user-exported functions. factorial.erl exports `fact/1`,
    // making the chunk-order list [fact/1, module_info/0, module_info/1]
    // (the compiler appends auto-generated exports last).
    let exports = &dm.metadata.exports;
    assert!(
        exports.len() >= 3,
        "factorial.beam must expose at least 3 exports (fact/1 + \
         module_info/{{0,1}}); got {}",
        exports.len()
    );
    let names: Vec<&str> = exports
        .iter()
        .map(|(name, _)| dm.atom(*name).unwrap().as_str())
        .collect();
    assert!(
        names.contains(&"fact"),
        "exports must include the user-defined fact/1: {names:?}"
    );
    assert!(
        names.iter().filter(|n| **n == "module_info").count() == 2,
        "exports must include module_info/0 + module_info/1: {names:?}"
    );

    let lowered_imports: Vec<_> = dm
        .imports
        .iter()
        .map(|(module, function, arity)| {
            (
                dm.atom(*module).unwrap().as_str(),
                dm.atom(*function).unwrap().as_str(),
                *arity,
            )
        })
        .collect();
    let source_imports: Vec<_> = module
        .imports
        .iter()
        .map(|import| (import.module.as_str(), import.name.as_str(), import.arity))
        .collect();
    assert_eq!(
        lowered_imports, source_imports,
        "lowering must preserve every ImpT entry in chunk order"
    );

    // attributes: the OTP compiler always injects an empty `[]` here
    // for modules without user-declared `-vsn`/`-deprecated`/etc. So
    // for factorial.erl we expect Some(Nil). If the loader dropped the
    // chunk, we'd see None; if a future iteration of the .erl source
    // adds attributes, this assertion can be tightened.
    assert!(
        dm.metadata.attributes.is_some(),
        "metadata.attributes must be Some (chunk present) for an OTP-compiled module",
    );
}

#[test]
fn real_fixture_has_canonical_function_ranges_and_resolved_targets() {
    let bytes = dreamvm_test_fixtures::fixture_bytes("factorial");
    let module = parse_beam(bytes).expect("factorial fixture parses");
    let lowered = lower(&module, &make_bif_table()).expect("factorial fixture lowers");

    let ranges: Vec<_> = lowered
        .function_instruction_ranges()
        .map(|function_range| function_range.instructions)
        .collect();
    assert_eq!(ranges, [3..19, 22..25, 28..32]);

    for function_range in lowered.function_instruction_ranges() {
        let entry = lowered
            .label_offsets
            .get(&function_range.function.entry)
            .copied()
            .expect("function entry resolves");
        assert_eq!(function_range.instructions.start, entry);
        assert!(function_range.instructions.start < function_range.instructions.end);
        assert!(function_range.instructions.end <= lowered.instructions.len());
        assert!(matches!(
            lowered.instructions[function_range.instructions.start],
            Instruction::Label { n } if n == function_range.function.entry.0
        ));
    }

    for instruction in &lowered.instructions {
        instruction.visit_label_targets(&mut |target| {
            let offset = lowered
                .label_offsets
                .get(&target)
                .copied()
                .expect("every semantic target resolves in a real module");
            assert!(matches!(
                lowered.instructions.get(offset),
                Some(Instruction::Label { n }) if *n == target.0
            ));
        });
    }
}

fn lower_fixture(name: &str) -> DreamModule {
    let module = parse_beam(dreamvm_test_fixtures::fixture_bytes(name))
        .unwrap_or_else(|error| panic!("{name}.beam must parse: {error}"));
    lower(&module, &make_bif_table())
        .unwrap_or_else(|error| panic!("{name}.beam must lower: {error}"))
}

fn named_function<'a>(
    module: &'a DreamModule,
    name: &str,
    arity: u32,
) -> &'a dreamvm_ir::FunctionIr {
    module
        .functions
        .iter()
        .find(|function| {
            module.atom(function.name).unwrap().as_str() == name && function.arity == arity
        })
        .unwrap_or_else(|| panic!("missing {name}/{arity}"))
}

fn find_instruction(
    module: &DreamModule,
    facts: &dreamvm_ir::FunctionFacts,
    predicate: impl Fn(&Instruction) -> bool,
) -> InstructionOffset {
    let range = facts.instruction_range();
    (range.start.index()..range.end.index())
        .map(InstructionOffset::new)
        .find(|offset| predicate(&module.instructions[offset.index()]))
        .expect("instruction must be present in the function range")
}

#[test]
fn factorial_facts_preserve_branches_calls_and_frame_transfers() {
    let module = lower_fixture("factorial");
    let function = named_function(&module, "fact", 1);
    let facts = module.analyze_function(function).expect("fact/1 analyzes");
    assert!(facts.unresolved_outcomes().is_empty());

    let test = find_instruction(&module, &facts, |instruction| {
        matches!(instruction, Instruction::IsEqExact { .. })
    });
    let test_edges: Vec<_> = facts
        .edges()
        .iter()
        .filter(|edge| edge.source == test)
        .collect();
    assert_eq!(test_edges.len(), 2);
    assert!(
        test_edges
            .iter()
            .any(|edge| matches!(edge.kind, ControlFlowEdgeKind::FallThrough))
    );
    assert!(
        test_edges
            .iter()
            .any(|edge| matches!(edge.kind, ControlFlowEdgeKind::BranchFailure))
    );

    let allocate = find_instruction(&module, &facts, |instruction| {
        matches!(
            instruction,
            Instruction::Allocate {
                stack_need: 1,
                live: 2
            }
        )
    });
    let allocate_edge = facts
        .edges()
        .iter()
        .find(|edge| edge.source == allocate)
        .expect("allocate has a successor");
    assert_eq!(
        allocate_edge.transfer.frame,
        FrameTransfer::Open { slots: 1 }
    );
    assert_eq!(
        facts
            .instruction(allocate_edge.target.expect("local successor"))
            .and_then(|instruction| instruction.pre_state())
            .map(|state| state.frame),
        Some(FrameState::Open { slots: 1 })
    );

    let call = find_instruction(&module, &facts, |instruction| {
        matches!(instruction, Instruction::Call { arity: 1, .. })
    });
    assert_eq!(
        facts
            .instruction(call)
            .expect("call facts exist")
            .term_uses(),
        &[Register::X(0)]
    );
    let call_return = facts
        .edges()
        .iter()
        .find(|edge| {
            edge.source == call && matches!(edge.kind, ControlFlowEdgeKind::CallReturn { .. })
        })
        .expect("recursive call has a returning edge");
    assert!(matches!(
        &call_return.kind,
        ControlFlowEdgeKind::CallReturn {
            target: CallTarget::Local {
                label: Label(2),
                arity: 1
            }
        }
    ));
    assert_eq!(call_return.transfer.term_definitions(), &[Register::X(0)]);
    assert_eq!(call_return.transfer.x_clobber, XRegisterClobber::From(0));
    assert_eq!(
        call_return.transfer.float_clobber,
        FloatRegisterClobber::All
    );
    assert_eq!(call_return.transfer.frame, FrameTransfer::Preserve);

    let deallocate = find_instruction(&module, &facts, |instruction| {
        matches!(instruction, Instruction::Deallocate { n: 1 })
    });
    let deallocate_edge = facts
        .edges()
        .iter()
        .find(|edge| edge.source == deallocate)
        .expect("deallocate has a successor");
    assert_eq!(
        deallocate_edge.transfer.frame,
        FrameTransfer::Close { slots: 1 }
    );
}

#[test]
fn try_fixture_facts_restore_handler_frame_and_exception_registers() {
    let module = lower_fixture("try_catch_test");
    let function = named_function(&module, "safe_divide", 2);
    let facts = module
        .analyze_function(function)
        .expect("safe_divide/2 analyzes");

    let try_install = find_instruction(&module, &facts, |instruction| {
        matches!(instruction, Instruction::Try { y: 0, .. })
    });
    let after_try = facts
        .edges()
        .iter()
        .find(|edge| edge.source == try_install)
        .and_then(|edge| edge.target)
        .expect("try install falls through");
    let installed = facts
        .instruction(after_try)
        .and_then(|instruction| instruction.pre_state())
        .and_then(|state| state.active_handler)
        .expect("try handler is active");
    assert_eq!(installed.kind, HandlerKind::Try);
    assert_eq!(installed.tag, 0);
    assert_eq!(installed.restore_frame, FrameState::Open { slots: 1 });

    let division = find_instruction(&module, &facts, |instruction| {
        matches!(instruction, Instruction::GcBif2 { .. })
    });
    let exception = facts
        .edges()
        .iter()
        .find(|edge| {
            edge.source == division
                && matches!(
                    edge.kind,
                    ControlFlowEdgeKind::ExceptionToHandler {
                        kind: HandlerKind::Try
                    }
                )
        })
        .expect("division can transfer to the try handler");
    assert_eq!(
        exception.transfer.term_definitions(),
        &[
            Register::X(0),
            Register::X(1),
            Register::X(2),
            Register::X(3)
        ]
    );
    let FrameTransfer::Restore(restore) = &exception.transfer.frame else {
        panic!("try exception must restore its handler frame");
    };
    assert_eq!(restore.source_slots(), 1);
    assert_eq!(restore.restored_slots(), 1);
    assert_eq!(restore.trimmed_slots(), 0);
    assert_eq!(restore.source_y(0), Some(0));
    assert_eq!(exception.target, Some(installed.target));

    let try_case = find_instruction(&module, &facts, |instruction| {
        matches!(instruction, Instruction::TryCase { y: 0 })
    });
    let try_case_facts = facts.instruction(try_case).expect("try_case facts exist");
    assert_eq!(try_case_facts.term_uses(), &[Register::X(3)]);
    assert!(try_case_facts.term_definitions().contains(&Register::X(0)));
    let try_case_success = facts
        .edges()
        .iter()
        .find(|edge| {
            edge.source == try_case && matches!(edge.kind, ControlFlowEdgeKind::FallThrough)
        })
        .expect("try_case falls through after consuming the handler");
    assert_eq!(
        try_case_success.transfer.x_clobber,
        XRegisterClobber::From(3)
    );
}

#[test]
fn nested_handlers_retain_exact_trimmed_restore_mappings_in_execution_ir() {
    let (atom_image, loci) = test_atom_image(&["restore_shape", "run"]);
    let name = loci[0];
    let function_name = loci[1];
    let instructions = vec![
        Instruction::Label { n: 1 },
        Instruction::Allocate {
            stack_need: 5,
            live: 0,
        },
        Instruction::Try {
            y: 4,
            fail: Label(3),
        },
        Instruction::Trim {
            words: 1,
            remaining: 4,
        },
        Instruction::Try {
            y: 2,
            fail: Label(2),
        },
        Instruction::Trim {
            words: 1,
            remaining: 3,
        },
        Instruction::Trim {
            words: 1,
            remaining: 2,
        },
        Instruction::Badmatch {
            src: Operand::Register(Register::X(0)),
        },
        Instruction::Label { n: 2 },
        Instruction::TryCase { y: 2 },
        Instruction::Badmatch {
            src: Operand::Register(Register::X(0)),
        },
        Instruction::Label { n: 3 },
        Instruction::TryCase { y: 4 },
        Instruction::Deallocate { n: 5 },
        Instruction::Return,
    ];
    let mut labels = dreamvm_ir::LabelOffsets::new();
    labels.insert(Label(1), 0);
    labels.insert(Label(2), 8);
    labels.insert(Label(3), 11);
    let module = DreamModule::with_defaults(
        atom_image,
        name,
        vec![dreamvm_ir::FunctionIr {
            name: function_name,
            arity: 0,
            entry: Label(1),
        }],
        instructions,
        labels,
    );
    let facts = module
        .analyze_function(&module.functions[0])
        .expect("nested trimmed handlers analyze");
    let restores = facts
        .edges()
        .iter()
        .filter_map(|edge| match &edge.transfer.frame {
            FrameTransfer::Restore(mapping) => Some((edge.source, edge.target, *mapping)),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(restores.len(), 2);

    let inner = restores
        .iter()
        .find(|(source, _, _)| source.index() == 7)
        .expect("inner exception restore");
    assert_eq!(inner.1, Some(InstructionOffset::new(8)));
    assert_eq!(inner.2.source_slots(), 2);
    assert_eq!(inner.2.restored_slots(), 4);
    assert_eq!(inner.2.trimmed_slots(), 2);
    assert_eq!(inner.2.source_y(1), None);
    assert_eq!(inner.2.source_y(2), Some(0));
    assert_eq!(inner.2.source_y(3), Some(1));
    assert_eq!(inner.2.source_y(4), None);

    let outer = restores
        .iter()
        .find(|(source, _, _)| source.index() == 10)
        .expect("outer exception restore");
    assert_eq!(outer.1, Some(InstructionOffset::new(11)));
    assert_eq!(outer.2.source_slots(), 4);
    assert_eq!(outer.2.restored_slots(), 5);
    assert_eq!(outer.2.trimmed_slots(), 1);

    let execution = facts.compiler_execution_ir();
    for (source, target, mapping) in restores {
        let action = execution
            .instruction(source)
            .expect("projected source instruction")
            .actions()
            .iter()
            .find(|action| matches!(&action.transfer.frame, FrameTransfer::Restore(_)))
            .expect("projected restore action");
        assert_eq!(action.source.function(), facts.source);
        assert_eq!(action.source.offset(), source);
        assert_eq!(action.target.map(|target| target.offset()), target);
        assert_eq!(action.transfer.frame, FrameTransfer::Restore(mapping));
    }
}

#[test]
fn catch_end_fixture_reports_collector_safe_conditional_sparse_statepoints() {
    let module = lower_fixture("try_catch_test");
    let function = named_function(&module, "catch_throw", 1);
    let facts = module
        .analyze_function(function)
        .expect("catch_throw/1 analyzes");
    let catch_end = find_instruction(&module, &facts, |instruction| {
        matches!(instruction, Instruction::CatchEnd { .. })
    });
    let catch_end_facts = facts.instruction(catch_end).expect("catch_end facts exist");
    let y = match module.instructions[catch_end.index()] {
        Instruction::CatchEnd { y } => y,
        _ => unreachable!("find_instruction returned catch_end"),
    };

    assert_eq!(
        catch_end_facts.effects(),
        &[
            SemanticEffect {
                subsite: InstructionSubsite::Instruction,
                kind: SemanticEffectKind::Handler(HandlerEffect::Consume {
                    kind: HandlerKind::Catch,
                    tag: y,
                }),
            },
            SemanticEffect {
                subsite: InstructionSubsite::CatchEndStacktrace,
                kind: SemanticEffectKind::RuntimeCall(RuntimeCallKind::Stacktrace),
            },
            SemanticEffect {
                subsite: InstructionSubsite::CatchEndStacktrace,
                kind: SemanticEffectKind::Heap(HeapEffect::Ensure { words: None }),
            },
            SemanticEffect {
                subsite: InstructionSubsite::CatchEndStacktrace,
                kind: SemanticEffectKind::Heap(HeapEffect::Consume(HeapValueKind::Stacktrace)),
            },
            SemanticEffect {
                subsite: InstructionSubsite::CatchEndExitTuple,
                kind: SemanticEffectKind::Heap(HeapEffect::Ensure { words: Some(3) }),
            },
            SemanticEffect {
                subsite: InstructionSubsite::CatchEndExitTuple,
                kind: SemanticEffectKind::Heap(HeapEffect::Consume(HeapValueKind::Tuple)),
            },
        ]
    );
    assert_eq!(
        catch_end_facts.liveness_inputs(),
        &[
            LivenessInput {
                subsite: InstructionSubsite::CatchEndStacktrace,
                reason: StatepointReason::OpaqueRuntime,
                roots: StatepointRoots::Exact(vec![Register::X(1), Register::X(2)]),
            },
            LivenessInput {
                subsite: InstructionSubsite::CatchEndExitTuple,
                reason: StatepointReason::GarbageCollection,
                roots: StatepointRoots::Exact(vec![Register::X(1)]),
            },
        ]
    );

    let instruction_pre_state = catch_end_facts
        .pre_state()
        .copied()
        .expect("catch_end is reachable");
    assert!(instruction_pre_state.active_handler.is_some());
    let expected_subsites = [
        InstructionSubsite::CatchEndStacktrace,
        InstructionSubsite::CatchEndExitTuple,
    ];
    assert_eq!(
        catch_end_facts.internal_subsites().len(),
        expected_subsites.len()
    );
    for (site, subsite) in catch_end_facts
        .internal_subsites()
        .iter()
        .zip(expected_subsites)
    {
        assert_eq!(site.site().offset(), catch_end);
        assert_eq!(site.site().subsite(), subsite);
        assert_eq!(site.pre_state(), instruction_pre_state);
        assert_eq!(site.actions().len(), 1);
        assert_eq!(site.actions()[0].source, site.site());
        assert_eq!(
            site.actions()[0].target.map(|target| target.offset()),
            Some(InstructionOffset::new(catch_end.index() + 1))
        );
        assert!(matches!(
            site.actions()[0].kind,
            ControlFlowEdgeKind::FallThrough
        ));
        assert!(!facts.unresolved_outcomes().iter().any(|proof| matches!(
            proof,
            UnresolvedOutcomeProof::InternalSitePrerequisiteUnavailable {
                instruction,
                subsite: actual,
                gap: InternalSiteProofGap::WholeFrameYInitializationUnavailable,
            } if *instruction == catch_end && *actual == subsite
        )));
    }
}

#[test]
fn nested_catch_end_subsites_stay_unavailable_without_y_initialization_facts() {
    let (atom_image, loci) = test_atom_image(&["nested_catch_sites", "run"]);
    let name = loci[0];
    let function_name = loci[1];
    let instructions = vec![
        Instruction::Label { n: 1 },
        Instruction::Allocate {
            stack_need: 3,
            live: 2,
        },
        Instruction::Catch {
            y: 0,
            fail: Label(2),
        },
        Instruction::Catch {
            y: 1,
            fail: Label(3),
        },
        Instruction::Send,
        Instruction::Label { n: 3 },
        Instruction::CatchEnd { y: 1 },
        Instruction::Label { n: 2 },
        Instruction::CatchEnd { y: 0 },
        Instruction::Deallocate { n: 3 },
        Instruction::Return,
    ];
    let mut labels = dreamvm_ir::LabelOffsets::new();
    labels.insert(Label(1), 0);
    labels.insert(Label(2), 7);
    labels.insert(Label(3), 5);
    let module = DreamModule::with_defaults(
        atom_image,
        name,
        vec![dreamvm_ir::FunctionIr {
            name: function_name,
            arity: 2,
            entry: Label(1),
        }],
        instructions,
        labels,
    );
    let facts = module
        .analyze_function(&module.functions[0])
        .expect("nested catches analyze");
    let inner_offset = InstructionOffset::new(6);
    let inner = facts
        .instruction(inner_offset)
        .expect("inner catch_end facts");
    let instruction_handler = inner
        .pre_state()
        .and_then(|state| state.active_handler)
        .expect("inner handler active at instruction entry");
    assert_eq!(instruction_handler.tag, 1);

    assert!(inner.internal_subsites().is_empty());
    for subsite in [
        InstructionSubsite::CatchEndStacktrace,
        InstructionSubsite::CatchEndExitTuple,
    ] {
        assert!(facts.unresolved_outcomes().iter().any(|proof| matches!(
            proof,
            UnresolvedOutcomeProof::InternalSitePrerequisiteUnavailable {
                instruction,
                subsite: actual,
                gap: InternalSiteProofGap::WholeFrameYInitializationUnavailable,
            } if *instruction == inner_offset && *actual == subsite
        )));
    }
}

#[test]
fn receive_facts_distinguish_message_and_timeout_resume_edges() {
    let module = lower_fixture("wait_timeout_test");
    let function = named_function(&module, "block", 0);
    let facts = module.analyze_function(function).expect("block/0 analyzes");
    let wait = find_instruction(&module, &facts, |instruction| {
        matches!(instruction, Instruction::WaitTimeout { .. })
    });
    assert_eq!(
        facts
            .instruction(wait)
            .and_then(|instruction| instruction.pre_state())
            .map(|state| state.frame),
        Some(FrameState::Open { slots: 0 })
    );
    let edges: Vec<_> = facts
        .edges()
        .iter()
        .filter(|edge| edge.source == wait)
        .collect();
    assert_eq!(edges.len(), 2);
    assert!(edges.iter().any(|edge| matches!(
        edge.kind,
        ControlFlowEdgeKind::Resume {
            kind: ResumeKind::Message
        }
    )));
    assert!(edges.iter().any(|edge| matches!(
        edge.kind,
        ControlFlowEdgeKind::Resume {
            kind: ResumeKind::Timeout
        }
    )));
    for edge in edges {
        assert_eq!(edge.transfer.x_clobber, XRegisterClobber::From(0));
        assert_eq!(edge.transfer.float_clobber, FloatRegisterClobber::All);
        assert_eq!(edge.transfer.frame, FrameTransfer::Preserve);
    }
    let wait_facts = facts.instruction(wait).expect("wait facts exist");
    assert!(
        wait_facts
            .effects()
            .iter()
            .any(|effect| matches!(effect.kind, SemanticEffectKind::Suspend))
    );
    assert_eq!(
        wait_facts.liveness_inputs(),
        &[LivenessInput {
            subsite: InstructionSubsite::Instruction,
            reason: StatepointReason::Suspension,
            roots: StatepointRoots::BackendDataflow,
        }]
    );
}

#[test]
fn compiler_execution_ir_preserves_commit_actions_and_provenance() {
    let module = lower_fixture("trace_events");
    let function = named_function(&module, "send_msg", 2);
    let facts = module
        .analyze_function(function)
        .expect("send_msg/2 analyzes");
    let execution = facts.compiler_execution_ir();

    assert_eq!(execution.source, facts.source);
    assert_eq!(execution.instruction_range(), facts.instruction_range());
    assert_eq!(execution.instructions().len(), facts.instructions().len());
    assert_eq!(execution.unresolved_outcomes(), facts.unresolved_outcomes());

    let send = find_instruction(&module, &facts, |instruction| {
        matches!(instruction, Instruction::Send)
    });
    let instruction = execution
        .instruction(send)
        .expect("send compiler node exists");
    assert_eq!(instruction.source.function, facts.source);
    assert_eq!(instruction.source.offset, send);
    assert_eq!(
        instruction.effects(),
        &[
            SemanticEffect {
                subsite: InstructionSubsite::Instruction,
                kind: SemanticEffectKind::RuntimeCall(RuntimeCallKind::Send),
            },
            SemanticEffect {
                subsite: InstructionSubsite::Instruction,
                kind: SemanticEffectKind::SendCommit,
            },
            SemanticEffect {
                subsite: InstructionSubsite::Instruction,
                kind: SemanticEffectKind::Raise(RaiseEffect::May),
            },
        ]
    );
    assert_eq!(instruction.statepoints().len(), 1);
    let statepoint = &instruction.statepoints()[0];
    assert_eq!(statepoint.source, instruction.source);
    assert_eq!(statepoint.subsite, InstructionSubsite::Instruction);
    assert_eq!(statepoint.reason, StatepointReason::SendCommit);
    assert_eq!(statepoint.roots, StatepointRoots::BackendDataflow);
    assert!(instruction.actions().iter().any(|action| matches!(
        action.kind,
        ControlFlowEdgeKind::Resume {
            kind: ResumeKind::RuntimeCompletion
        }
    )));
    assert!(
        instruction
            .actions()
            .iter()
            .any(|action| matches!(action.kind, ControlFlowEdgeKind::ExceptionEscape))
    );
    for action in instruction.actions() {
        assert_eq!(action.source.source(), instruction.source);
        if let Some(target) = action.target {
            assert_eq!(target.function(), facts.source);
        }
    }

    let receive_function = named_function(&module, "recv_one", 0);
    let receive_facts = module
        .analyze_function(receive_function)
        .expect("recv_one/0 analyzes");
    let receive_execution = receive_facts.compiler_execution_ir();
    let remove_message = find_instruction(&module, &receive_facts, |instruction| {
        matches!(instruction, Instruction::RemoveMessage)
    });
    let remove_message = receive_execution
        .instruction(remove_message)
        .expect("remove_message compiler node exists");
    assert_eq!(
        remove_message.effects(),
        &[SemanticEffect {
            subsite: InstructionSubsite::Instruction,
            kind: SemanticEffectKind::Mailbox(MailboxEffect::Commit),
        }]
    );
    assert_eq!(remove_message.statepoints().len(), 1);
    assert_eq!(
        remove_message.statepoints()[0].reason,
        StatepointReason::MailboxCommit
    );
    assert_eq!(
        remove_message.statepoints()[0].source,
        remove_message.source
    );
}

#[test]
fn fused_fun_tail_call_leaves_residual_instructions_unreachable() {
    let module = lower_fixture("fun_call_test");
    let function = named_function(&module, "compose", 2);
    let facts = module
        .analyze_function(function)
        .expect("compose/2 analyzes");
    let tail = find_instruction(&module, &facts, |instruction| {
        matches!(
            instruction,
            Instruction::CallFunLast {
                arity: 1,
                dealloc: 0
            }
        )
    });
    let tail_edge = facts
        .edges()
        .iter()
        .find(|edge| edge.source == tail)
        .expect("fused fun tail call exits");
    assert!(matches!(
        tail_edge.kind,
        ControlFlowEdgeKind::TailTransfer {
            target: CallTarget::Fun { arity: 1 }
        }
    ));
    assert_eq!(tail_edge.transfer.frame, FrameTransfer::Close { slots: 0 });
    for offset in [tail.index() + 1, tail.index() + 2] {
        assert!(matches!(
            facts
                .instruction(InstructionOffset::new(offset))
                .expect("residual stays in the canonical range")
                .reachability,
            InstructionReachability::Unreachable
        ));
    }
}

#[test]
fn reds_facts_track_trimmed_frames_calls_and_final_deallocation() {
    let module = lower_fixture("bif_reduction_cost");
    let function = named_function(&module, "reds", 1);
    let facts = module.analyze_function(function).expect("reds/1 analyzes");
    assert!(facts.unresolved_outcomes().is_empty());

    let range = facts.instruction_range();
    let trims: Vec<_> = (range.start.index()..range.end.index())
        .map(InstructionOffset::new)
        .filter(|offset| {
            matches!(
                module.instructions[offset.index()],
                Instruction::Trim { .. }
            )
        })
        .collect();
    assert_eq!(trims.len(), 2);
    assert_eq!(
        facts
            .instruction(trims[0])
            .and_then(|instruction| instruction.pre_state())
            .map(|state| state.frame),
        Some(FrameState::Open { slots: 3 })
    );
    assert_eq!(
        facts
            .edges()
            .iter()
            .find(|edge| edge.source == trims[0])
            .expect("first trim falls through")
            .transfer
            .frame,
        FrameTransfer::Trim {
            words: 1,
            remaining: 2
        }
    );
    assert_eq!(
        facts
            .instruction(trims[1])
            .and_then(|instruction| instruction.pre_state())
            .map(|state| state.frame),
        Some(FrameState::Open { slots: 2 })
    );

    let fun_call = find_instruction(&module, &facts, |instruction| {
        matches!(instruction, Instruction::CallFun2 { arity: 0, .. })
    });
    let fun_return = facts
        .edges()
        .iter()
        .find(|edge| {
            edge.source == fun_call
                && matches!(
                    edge.kind,
                    ControlFlowEdgeKind::CallReturn {
                        target: CallTarget::Fun { arity: 0 }
                    }
                )
        })
        .expect("fun call returns inside reds/1");
    assert_eq!(fun_return.transfer.x_clobber, XRegisterClobber::From(0));
    assert_eq!(fun_return.transfer.frame, FrameTransfer::Preserve);

    let subtract = find_instruction(&module, &facts, |instruction| {
        matches!(
            instruction,
            Instruction::GcBif2 {
                live: 2,
                fail: Label::NO_FAIL,
                ..
            }
        )
    });
    assert_eq!(
        facts
            .instruction(subtract)
            .expect("subtract facts exist")
            .liveness_inputs(),
        &[LivenessInput {
            subsite: InstructionSubsite::Instruction,
            reason: StatepointReason::OpaqueRuntime,
            roots: StatepointRoots::LiveXPrefix(2),
        }]
    );

    let deallocate = find_instruction(&module, &facts, |instruction| {
        matches!(instruction, Instruction::Deallocate { n: 1 })
    });
    assert_eq!(
        facts
            .instruction(deallocate)
            .and_then(|instruction| instruction.pre_state())
            .map(|state| state.frame),
        Some(FrameState::Open { slots: 1 })
    );
}

#[test]
fn bs_match_retains_command_liveness_but_withholds_unproved_actions() {
    let module = lower_fixture("bin_match");
    let function = named_function(&module, "parse_header", 1);
    let facts = module
        .analyze_function(function)
        .expect("parse_header/1 analyzes");
    let bit_match = find_instruction(&module, &facts, |instruction| {
        matches!(instruction, Instruction::BsMatch { .. })
    });
    let instruction = facts.instruction(bit_match).expect("bs_match facts exist");
    let observed: Vec<_> = instruction
        .liveness_inputs()
        .iter()
        .map(|input| (input.subsite, input.roots.clone()))
        .collect();
    assert_eq!(
        observed,
        [
            (
                InstructionSubsite::BsMatchCommand(1),
                StatepointRoots::LiveXPrefix(1)
            ),
            (
                InstructionSubsite::BsMatchCommand(2),
                StatepointRoots::LiveXPrefix(2)
            ),
            (
                InstructionSubsite::BsMatchCommand(3),
                StatepointRoots::LiveXPrefix(3)
            ),
        ]
    );
    let heap_subsites: Vec<_> = instruction
        .effects()
        .iter()
        .filter_map(|effect| {
            matches!(
                effect.kind,
                SemanticEffectKind::Heap(HeapEffect::Ensure { .. })
            )
            .then_some(effect.subsite)
        })
        .collect();
    assert_eq!(
        heap_subsites,
        [
            InstructionSubsite::BsMatchCommand(1),
            InstructionSubsite::BsMatchCommand(2),
            InstructionSubsite::BsMatchCommand(3),
        ]
    );

    assert!(instruction.internal_subsites().is_empty());
    for (command, live) in [(1, 1), (2, 2), (3, 3)] {
        for gap in [
            InternalSiteProofGap::MatchContextTypeUnavailable,
            InternalSiteProofGap::WholeFrameYInitializationUnavailable,
        ] {
            assert!(facts.unresolved_outcomes().iter().any(|proof| matches!(
                proof,
                UnresolvedOutcomeProof::UnprovenBsMatchCommand {
                    instruction,
                    command: actual,
                    gap: BsMatchProofGap::SitePrerequisite { gap: actual_gap },
                    ..
                } if *instruction == bit_match && *actual == command && *actual_gap == gap
            )));
        }
        assert!(facts.unresolved_outcomes().iter().any(|proof| matches!(
            proof,
            UnresolvedOutcomeProof::UnprovenBsMatchCommand {
                instruction,
                command: actual,
                gap: BsMatchProofGap::LivePrefixInitializationUnproven { live: actual_live },
                ..
            } if *instruction == bit_match && *actual == command && *actual_live == live
        )));
    }
    assert!(!facts.unresolved_outcomes().iter().any(|proof| matches!(
        proof,
        UnresolvedOutcomeProof::UnprovenBsMatchCommand {
            gap: BsMatchProofGap::PriorCommandUnresolved { .. },
            ..
        }
    )));
}

#[test]
fn compiler_execution_ir_keeps_unproved_command_statepoints_logical() {
    let module = lower_fixture("bin_match");
    let function = named_function(&module, "parse_header", 1);
    let facts = module
        .analyze_function(function)
        .expect("parse_header/1 analyzes");
    let execution = facts.compiler_execution_ir();
    let bit_match = find_instruction(&module, &facts, |instruction| {
        matches!(instruction, Instruction::BsMatch { .. })
    });
    let instruction = execution
        .instruction(bit_match)
        .expect("bs_match compiler node exists");

    let observed: Vec<_> = instruction
        .statepoints()
        .iter()
        .map(|statepoint| {
            assert_eq!(statepoint.source, instruction.source);
            assert_eq!(statepoint.reason, StatepointReason::GarbageCollection);
            assert!(instruction.statepoint_facts(statepoint).is_none());
            (statepoint.subsite, statepoint.roots.clone())
        })
        .collect();
    assert_eq!(
        observed,
        [
            (
                InstructionSubsite::BsMatchCommand(1),
                StatepointRoots::LiveXPrefix(1)
            ),
            (
                InstructionSubsite::BsMatchCommand(2),
                StatepointRoots::LiveXPrefix(2)
            ),
            (
                InstructionSubsite::BsMatchCommand(3),
                StatepointRoots::LiveXPrefix(3)
            ),
        ]
    );
    let effects: Vec<_> = instruction
        .effects()
        .iter()
        .filter_map(|effect| {
            matches!(
                effect.kind,
                SemanticEffectKind::Heap(HeapEffect::Ensure { .. })
            )
            .then_some(effect.subsite)
        })
        .collect();
    assert_eq!(
        effects,
        observed
            .iter()
            .map(|(subsite, _)| *subsite)
            .collect::<Vec<_>>()
    );
}

fn constructed_bs_match_module_with_context(
    name: &str,
    ctx: Operand,
    commands: Vec<BsMatchCommand>,
) -> DreamModule {
    let (atom_image, loci) = test_atom_image(&[name, "run"]);
    let module_name = loci[0];
    let function_name = loci[1];
    let mut labels = dreamvm_ir::LabelOffsets::new();
    labels.insert(Label(1), 0);
    labels.insert(Label(2), 3);
    DreamModule::with_defaults(
        atom_image,
        module_name,
        vec![dreamvm_ir::FunctionIr {
            name: function_name,
            arity: 1,
            entry: Label(1),
        }],
        vec![
            Instruction::Label { n: 1 },
            Instruction::BsMatch {
                fail: Label(2),
                ctx,
                commands,
            },
            Instruction::Return,
            Instruction::Label { n: 2 },
            Instruction::Return,
        ],
        labels,
    )
}

fn constructed_bs_match_module(name: &str, commands: Vec<BsMatchCommand>) -> DreamModule {
    constructed_bs_match_module_with_context(name, Operand::Register(Register::X(0)), commands)
}

fn assert_bs_match_site_is_unresolved(
    module: &DreamModule,
    expected_remaining: BsMatchRemainingProof,
    expected_gap: BsMatchProofGap,
) {
    let facts = module
        .analyze_function(&module.functions[0])
        .expect("malformed command sequence remains analyzable and fail-closed");
    assert!(facts.unresolved_outcomes().iter().any(|proof| matches!(
        proof,
        UnresolvedOutcomeProof::UnprovenBsMatchCommand {
            instruction,
            remaining,
            gap,
            ..
        } if *instruction == InstructionOffset::new(1)
            && *remaining == expected_remaining
            && *gap == expected_gap
    )));
    let instruction = facts
        .instruction(InstructionOffset::new(1))
        .expect("constructed bs_match facts");
    assert!(instruction.internal_subsites().is_empty());
    let execution = facts.compiler_execution_ir();
    let node = execution
        .instruction(InstructionOffset::new(1))
        .expect("constructed compiler node");
    assert_eq!(node.statepoints().len(), 1);
    assert!(node.statepoint_facts(&node.statepoints()[0]).is_none());
}

#[test]
fn bs_match_replay_subtracts_encoded_size_not_runtime_field_width() {
    // Unit-level semantic replay deliberately covers a valid command shape
    // independently of the current compiler's normalization choices. OTP 29's
    // integer/binary `validate_bs_match/5` clause passes encoded `Size`, not
    // `Size * Unit`, to `consume_bits/3`.
    let integer = constructed_bs_match_module(
        "encoded_integer_size",
        vec![
            BsMatchCommand::EnsureAtLeast { size: 8, unit: 1 },
            BsMatchCommand::Integer {
                live: 0,
                flags: BsFieldFlags::default(),
                size: 2,
                unit: 8,
                dst: Register::X(1),
            },
        ],
    );
    let facts = integer
        .analyze_function(&integer.functions[0])
        .expect("constructed integer command shape analyzes");
    assert!(!facts.unresolved_outcomes().iter().any(|proof| matches!(
        proof,
        UnresolvedOutcomeProof::UnprovenBsMatchCommand {
            command: 1,
            gap: BsMatchProofGap::InsufficientEnsuredBits { .. },
            ..
        }
    )));
    assert!(facts.unresolved_outcomes().iter().any(|proof| matches!(
        proof,
        UnresolvedOutcomeProof::UnprovenBsMatchCommand {
            command: 1,
            remaining: BsMatchRemainingProof::Ensured(8),
            gap: BsMatchProofGap::SitePrerequisite {
                gap: InternalSiteProofGap::MatchContextTypeUnavailable,
            },
            ..
        }
    )));

    let binary = constructed_bs_match_module(
        "encoded_binary_size",
        vec![
            BsMatchCommand::EnsureExactly { stride: 7 },
            BsMatchCommand::Binary {
                live: 0,
                flags: BsFieldFlags::default(),
                size: Some(1),
                unit: 8,
                dst: Register::X(1),
            },
        ],
    );
    let facts = binary
        .analyze_function(&binary.functions[0])
        .expect("fixed binary command shape analyzes");
    assert!(!facts.unresolved_outcomes().iter().any(|proof| matches!(
        proof,
        UnresolvedOutcomeProof::UnprovenBsMatchCommand {
            command: 1,
            gap: BsMatchProofGap::InsufficientEnsuredBits { .. },
            ..
        }
    )));

    let insufficient = constructed_bs_match_module(
        "insufficient_encoded_size",
        vec![
            BsMatchCommand::EnsureExactly { stride: 1 },
            BsMatchCommand::Integer {
                live: 0,
                flags: BsFieldFlags::default(),
                size: 2,
                unit: 8,
                dst: Register::X(1),
            },
        ],
    );
    assert_bs_match_site_is_unresolved(
        &insufficient,
        BsMatchRemainingProof::Ensured(1),
        BsMatchProofGap::InsufficientEnsuredBits { required: 2 },
    );

    let variable_binary = constructed_bs_match_module(
        "variable_binary_site",
        vec![BsMatchCommand::Binary {
            live: 0,
            flags: BsFieldFlags::default(),
            size: None,
            unit: 8,
            dst: Register::X(1),
        }],
    );
    assert_bs_match_site_is_unresolved(
        &variable_binary,
        BsMatchRemainingProof::Ensured(0),
        BsMatchProofGap::VariableBinarySize,
    );
}

#[test]
fn get_tail_resets_the_ensured_budget_before_a_consuming_suffix() {
    let get_tail = constructed_bs_match_module(
        "get_tail_resets_ensure",
        vec![
            BsMatchCommand::EnsureExactly { stride: 8 },
            BsMatchCommand::GetTail {
                live: 1,
                unit: 8,
                dst: Register::X(1),
            },
            BsMatchCommand::Integer {
                live: 0,
                flags: BsFieldFlags::default(),
                size: 1,
                unit: 8,
                dst: Register::X(2),
            },
        ],
    );
    let facts = get_tail
        .analyze_function(&get_tail.functions[0])
        .expect("the invalid suffix remains analyzable and fail-closed");
    assert!(facts.unresolved_outcomes().iter().any(|proof| matches!(
        proof,
        UnresolvedOutcomeProof::UnprovenBsMatchCommand {
            instruction,
            command: 2,
            remaining: BsMatchRemainingProof::Ensured(0),
            gap: BsMatchProofGap::InsufficientEnsuredBits { required: 1 },
        } if *instruction == InstructionOffset::new(1)
    )));
    let instruction = facts
        .instruction(InstructionOffset::new(1))
        .expect("constructed bs_match facts");
    assert!(instruction.internal_subsites().is_empty());
    assert!(facts.unresolved_outcomes().iter().any(|proof| matches!(
        proof,
        UnresolvedOutcomeProof::UnprovenBsMatchCommand {
            command: 1,
            gap: BsMatchProofGap::SitePrerequisite {
                gap: InternalSiteProofGap::MatchContextTailUnitUnavailable,
            },
            ..
        }
    )));
    let execution = facts.compiler_execution_ir();
    let node = execution
        .instruction(InstructionOffset::new(1))
        .expect("constructed compiler node");
    assert!(node.statepoint_facts(&node.statepoints()[0]).is_none());
    assert!(node.statepoint_facts(&node.statepoints()[1]).is_none());
}

#[test]
fn bs_match_verify_live_replays_bounds_and_initialized_prefix_proof() {
    for (name, live, expected_gap) in [
        (
            "unproved_live_one",
            1,
            BsMatchProofGap::LivePrefixInitializationUnproven { live: 1 },
        ),
        (
            "unproved_live_limit",
            1023,
            BsMatchProofGap::LivePrefixInitializationUnproven { live: 1023 },
        ),
        (
            "invalid_live_above_limit",
            1024,
            BsMatchProofGap::InvalidLiveCount { live: 1024 },
        ),
    ] {
        let module = constructed_bs_match_module_with_context(
            name,
            Operand::Register(Register::X(0)),
            vec![
                BsMatchCommand::EnsureExactly { stride: 0 },
                BsMatchCommand::GetTail {
                    live,
                    unit: 1,
                    dst: Register::X(0),
                },
            ],
        );
        assert_bs_match_site_is_unresolved(
            &module,
            BsMatchRemainingProof::Ensured(0),
            expected_gap,
        );
    }

    let zero = constructed_bs_match_module_with_context(
        "context_outside_zero_live",
        Operand::Register(Register::X(0)),
        vec![
            BsMatchCommand::EnsureExactly { stride: 0 },
            BsMatchCommand::GetTail {
                live: 0,
                unit: 1,
                dst: Register::X(0),
            },
        ],
    );
    assert_bs_match_site_is_unresolved(
        &zero,
        BsMatchRemainingProof::Ensured(0),
        BsMatchProofGap::ContextOutsideLivePrefix {
            context: 0,
            live: 0,
        },
    );
}

#[test]
fn bs_match_literal_and_y_contexts_do_not_invent_outer_type_proof() {
    let literal = constructed_bs_match_module_with_context(
        "literal_match_context",
        Operand::Literal(Box::new(ModuleValue::Nil)),
        vec![BsMatchCommand::GetTail {
            live: 0,
            unit: 1,
            dst: Register::X(0),
        }],
    );
    assert_bs_match_site_is_unresolved(
        &literal,
        BsMatchRemainingProof::Ensured(0),
        BsMatchProofGap::SitePrerequisite {
            gap: InternalSiteProofGap::InvalidMatchContextOperand,
        },
    );

    let (atom_image, loci) = test_atom_image(&["y_match_context", "run"]);
    let module_name = loci[0];
    let function_name = loci[1];
    let mut labels = dreamvm_ir::LabelOffsets::new();
    labels.insert(Label(1), 0);
    labels.insert(Label(2), 6);
    let y_context = DreamModule::with_defaults(
        atom_image,
        module_name,
        vec![dreamvm_ir::FunctionIr {
            name: function_name,
            arity: 1,
            entry: Label(1),
        }],
        vec![
            Instruction::Label { n: 1 },
            Instruction::Allocate {
                stack_need: 1,
                live: 1,
            },
            Instruction::Move {
                src: Operand::Register(Register::X(0)),
                dst: Register::Y(0),
            },
            Instruction::BsMatch {
                fail: Label(2),
                ctx: Operand::Register(Register::Y(0)),
                commands: vec![BsMatchCommand::GetTail {
                    live: 0,
                    unit: 1,
                    dst: Register::X(0),
                }],
            },
            Instruction::Deallocate { n: 1 },
            Instruction::Return,
            Instruction::Label { n: 2 },
            Instruction::Deallocate { n: 1 },
            Instruction::Return,
        ],
        labels,
    );
    let facts = y_context
        .analyze_function(&y_context.functions[0])
        .expect("structurally valid Y context remains fail-closed");
    let instruction = InstructionOffset::new(3);
    for gap in [
        InternalSiteProofGap::MatchContextTypeUnavailable,
        InternalSiteProofGap::MatchContextTailUnitUnavailable,
        InternalSiteProofGap::WholeFrameYInitializationUnavailable,
    ] {
        assert!(facts.unresolved_outcomes().iter().any(|proof| matches!(
            proof,
            UnresolvedOutcomeProof::UnprovenBsMatchCommand {
                instruction: actual_instruction,
                command: 0,
                gap: BsMatchProofGap::SitePrerequisite { gap: actual_gap },
                ..
            } if *actual_instruction == instruction && *actual_gap == gap
        )));
    }
    assert!(
        facts
            .instruction(instruction)
            .expect("Y-context bs_match facts")
            .internal_subsites()
            .is_empty()
    );
}

#[test]
fn bs_match_rejects_invalid_ensure_units_and_eq_widths() {
    let invalid_unit = constructed_bs_match_module(
        "invalid_ensure_unit",
        vec![
            BsMatchCommand::EnsureAtLeast { size: 8, unit: 0 },
            BsMatchCommand::GetTail {
                live: 0,
                unit: 1,
                dst: Register::X(0),
            },
        ],
    );
    let facts = invalid_unit
        .analyze_function(&invalid_unit.functions[0])
        .expect("zero ensure unit remains analyzable and fail-closed");
    assert!(facts.unresolved_outcomes().iter().any(|proof| matches!(
        proof,
        UnresolvedOutcomeProof::UnprovenBsMatchCommand {
            command: 0,
            gap: BsMatchProofGap::InvalidEnsureUnit { unit: 0 },
            ..
        }
    )));
    assert!(facts.unresolved_outcomes().iter().any(|proof| matches!(
        proof,
        UnresolvedOutcomeProof::UnprovenBsMatchCommand {
            command: 1,
            gap: BsMatchProofGap::PriorCommandUnresolved { command: 0 },
            ..
        }
    )));

    for unit in [1, 257, u32::MAX] {
        let module = constructed_bs_match_module(
            "positive_ensure_unit",
            vec![
                BsMatchCommand::EnsureAtLeast { size: 0, unit },
                BsMatchCommand::GetTail {
                    live: 0,
                    unit: 1,
                    dst: Register::X(0),
                },
            ],
        );
        let facts = module
            .analyze_function(&module.functions[0])
            .expect("every positive command-validator unit analyzes");
        assert!(!facts.unresolved_outcomes().iter().any(|proof| matches!(
            proof,
            UnresolvedOutcomeProof::UnprovenBsMatchCommand {
                gap: BsMatchProofGap::InvalidEnsureUnit { .. }
                    | BsMatchProofGap::PriorCommandUnresolved { .. },
                ..
            }
        )));
    }

    let invalid_eq = constructed_bs_match_module(
        "invalid_eq_width",
        vec![
            BsMatchCommand::EnsureExactly { stride: 65 },
            BsMatchCommand::Eq { bits: 65, value: 0 },
            BsMatchCommand::GetTail {
                live: 0,
                unit: 1,
                dst: Register::X(0),
            },
        ],
    );
    let facts = invalid_eq
        .analyze_function(&invalid_eq.functions[0])
        .expect("invalid equality width remains analyzable and fail-closed");
    assert!(facts.unresolved_outcomes().iter().any(|proof| matches!(
        proof,
        UnresolvedOutcomeProof::UnprovenBsMatchCommand {
            command: 1,
            remaining: BsMatchRemainingProof::Ensured(65),
            gap: BsMatchProofGap::InvalidEqWidth { bits: 65 },
            ..
        }
    )));
    assert!(facts.unresolved_outcomes().iter().any(|proof| matches!(
        proof,
        UnresolvedOutcomeProof::UnprovenBsMatchCommand {
            command: 2,
            gap: BsMatchProofGap::PriorCommandUnresolved { command: 1 },
            ..
        }
    )));

    let valid_eq = constructed_bs_match_module(
        "valid_eq_width_limit",
        vec![
            BsMatchCommand::EnsureExactly { stride: 64 },
            BsMatchCommand::Eq { bits: 64, value: 0 },
            BsMatchCommand::GetTail {
                live: 0,
                unit: u32::MAX,
                dst: Register::X(0),
            },
        ],
    );
    let facts = valid_eq
        .analyze_function(&valid_eq.functions[0])
        .expect("64-bit equality width is valid");
    assert!(!facts.unresolved_outcomes().iter().any(|proof| matches!(
        proof,
        UnresolvedOutcomeProof::UnprovenBsMatchCommand {
            gap: BsMatchProofGap::InvalidEqWidth { .. }
                | BsMatchProofGap::PriorCommandUnresolved { .. },
            ..
        }
    )));
    assert!(
        facts
            .instruction(InstructionOffset::new(1))
            .expect("bs_match facts")
            .internal_subsites()
            .is_empty()
    );
}

#[test]
fn every_invalid_bs_match_command_poisons_the_suffix() {
    let malformed = vec![
        BsMatchCommand::EnsureAtLeast { size: 0, unit: 0 },
        BsMatchCommand::Eq { bits: 65, value: 0 },
        BsMatchCommand::Eq { bits: 1, value: 0 },
        BsMatchCommand::Skip { stride: 1 },
        BsMatchCommand::Integer {
            live: 0,
            flags: BsFieldFlags::default(),
            size: 1,
            unit: 1,
            dst: Register::X(0),
        },
        BsMatchCommand::Binary {
            live: 0,
            flags: BsFieldFlags::default(),
            size: Some(1),
            unit: 1,
            dst: Register::X(0),
        },
        BsMatchCommand::Binary {
            live: 0,
            flags: BsFieldFlags::default(),
            size: None,
            unit: 1,
            dst: Register::X(0),
        },
        BsMatchCommand::GetTail {
            live: 0,
            unit: 1,
            dst: Register::X(0),
        },
        BsMatchCommand::Utf8 {
            live: 0,
            flags: BsFieldFlags::default(),
            dst: Register::X(0),
        },
        BsMatchCommand::Utf16 {
            live: 0,
            flags: BsFieldFlags::default(),
            dst: Register::X(0),
        },
        BsMatchCommand::Utf32 {
            live: 0,
            flags: BsFieldFlags::default(),
            dst: Register::X(0),
        },
    ];

    for (case, malformed) in malformed.into_iter().enumerate() {
        let module = constructed_bs_match_module(
            &format!("poisoned_bs_match_suffix_{case}"),
            vec![
                malformed,
                BsMatchCommand::EnsureExactly { stride: 0 },
                BsMatchCommand::GetTail {
                    live: 0,
                    unit: 1,
                    dst: Register::X(0),
                },
            ],
        );
        let facts = module
            .analyze_function(&module.functions[0])
            .expect("malformed command suffix remains analyzable and fail-closed");
        assert!(facts.unresolved_outcomes().iter().any(|proof| matches!(
            proof,
            UnresolvedOutcomeProof::UnprovenBsMatchCommand {
                command: 2,
                gap: BsMatchProofGap::PriorCommandUnresolved { command: 0 },
                ..
            }
        )));
        assert!(
            facts
                .instruction(InstructionOffset::new(1))
                .expect("constructed bs_match facts")
                .internal_subsites()
                .is_empty()
        );
    }
}

#[test]
fn never_matches_has_only_a_failure_edge_and_hides_its_suffix() {
    let instruction = Instruction::BsMatch {
        fail: Label(2),
        ctx: Operand::Register(Register::X(0)),
        commands: vec![
            BsMatchCommand::Integer {
                live: 0,
                flags: BsFieldFlags::default(),
                size: 1,
                unit: 1,
                dst: Register::X(1),
            },
            BsMatchCommand::NeverMatches,
            BsMatchCommand::GetTail {
                live: 7,
                unit: 1,
                dst: Register::X(2),
            },
        ],
    };
    let module = constructed_bs_match_module(
        "never_matches_suffix",
        match &instruction {
            Instruction::BsMatch { commands, .. } => commands.clone(),
            _ => unreachable!(),
        },
    );
    assert_eq!(module.instructions[1].flow(), InstructionFlow::Jump);

    let mut definitions = Vec::new();
    module.instructions[1].visit_term_register_defs(&mut |register| definitions.push(register));
    assert!(
        definitions.is_empty(),
        "a failed command list commits neither prefix nor suffix bindings"
    );

    let facts = module
        .analyze_function(&module.functions[0])
        .expect("unconditional bs_match failure remains structurally analyzable");
    let source = InstructionOffset::new(1);
    let edges = facts
        .edges()
        .iter()
        .filter(|edge| edge.source == source)
        .collect::<Vec<_>>();
    assert_eq!(edges.len(), 1);
    assert!(matches!(edges[0].kind, ControlFlowEdgeKind::BranchFailure));
    assert_eq!(edges[0].target, Some(InstructionOffset::new(3)));
    assert!(matches!(
        facts
            .instruction(InstructionOffset::new(2))
            .expect("fall-through residual remains in the canonical range")
            .reachability,
        InstructionReachability::Unreachable
    ));

    let command_facts = facts.instruction(source).expect("bs_match facts");
    assert_eq!(command_facts.liveness_inputs().len(), 1);
    assert_eq!(
        command_facts.liveness_inputs()[0].subsite,
        InstructionSubsite::BsMatchCommand(0)
    );
    assert!(facts.unresolved_outcomes().iter().all(|proof| !matches!(
        proof,
        UnresolvedOutcomeProof::UnprovenBsMatchCommand { command: 2, .. }
    )));
}

#[test]
fn folded_utf_bs_match_subsite_remains_an_unresolved_native_proof() {
    let (atom_image, loci) = test_atom_image(&["folded_utf_site", "run"]);
    let name = loci[0];
    let function_name = loci[1];
    let instructions = vec![
        Instruction::Label { n: 1 },
        Instruction::BsMatch {
            fail: Label(2),
            ctx: Operand::Register(Register::X(0)),
            commands: vec![BsMatchCommand::Utf8 {
                live: 1,
                flags: BsFieldFlags::default(),
                dst: Register::X(1),
            }],
        },
        Instruction::Return,
        Instruction::Label { n: 2 },
        Instruction::Return,
    ];
    let mut labels = dreamvm_ir::LabelOffsets::new();
    labels.insert(Label(1), 0);
    labels.insert(Label(2), 3);
    let module = DreamModule::with_defaults(
        atom_image,
        name,
        vec![dreamvm_ir::FunctionIr {
            name: function_name,
            arity: 1,
            entry: Label(1),
        }],
        instructions,
        labels,
    );
    let facts = module
        .analyze_function(&module.functions[0])
        .expect("forward-looking command stays analyzable but unresolved");
    assert_eq!(
        facts.unresolved_outcomes(),
        &[UnresolvedOutcomeProof::FoldedBsMatchUtfCommand {
            instruction: InstructionOffset::new(1),
            command: 0,
        }]
    );
    let instruction = facts
        .instruction(InstructionOffset::new(1))
        .expect("bs_match facts");
    assert!(instruction.internal_subsites().is_empty());

    let execution = facts.compiler_execution_ir();
    let node = execution
        .instruction(InstructionOffset::new(1))
        .expect("compiler bs_match node");
    let statepoint = &node.statepoints()[0];
    assert_eq!(statepoint.subsite, InstructionSubsite::BsMatchCommand(0));
    assert!(node.statepoint_facts(statepoint).is_none());
}

#[test]
fn module_semantic_identity_reuses_raw_digest_and_separates_synthetic_modules() {
    let raw_a = lower_fixture("factorial");
    let raw_b = lower_fixture("factorial");
    assert_eq!(raw_a.semantic_identity(), raw_b.semantic_identity());
    assert!(matches!(
        raw_a.semantic_identity().source(),
        dreamvm_ir::BeamSourceIdentity::RawBeam(_)
    ));
    assert_eq!(raw_a.semantic_identity().synthetic_generation(), None);

    let synthetic_a = DreamModule::with_defaults(
        raw_a.atom_image.clone(),
        raw_a.name,
        Vec::new(),
        Vec::new(),
        dreamvm_ir::LabelOffsets::new(),
    );
    let synthetic_b = DreamModule::with_defaults(
        raw_a.atom_image.clone(),
        raw_a.name,
        Vec::new(),
        Vec::new(),
        dreamvm_ir::LabelOffsets::new(),
    );
    assert_ne!(
        synthetic_a.semantic_identity(),
        synthetic_b.semantic_identity()
    );
    assert!(
        synthetic_a
            .semantic_identity()
            .synthetic_generation()
            .is_some()
    );
}

#[test]
fn adjacent_standalone_deallocate_tail_call_keeps_frame_mismatch_fatal() {
    let (atom_image, loci) = test_atom_image(&["shape", "run"]);
    let name = loci[0];
    let function_name = loci[1];
    let instructions = vec![
        Instruction::Label { n: 1 },
        Instruction::Allocate {
            stack_need: 1,
            live: 0,
        },
        Instruction::Deallocate { n: 2 },
        Instruction::CallOnly {
            arity: 0,
            label: Label(1),
        },
    ];
    let mut labels = dreamvm_ir::LabelOffsets::new();
    labels.insert(Label(1), 0);
    let module = DreamModule::with_defaults(
        atom_image,
        name,
        vec![dreamvm_ir::FunctionIr {
            name: function_name,
            arity: 0,
            entry: Label(1),
        }],
        instructions,
        labels,
    );
    assert!(
        !module.is_source_atomic_tail_call_deallocation(2),
        "synthetic adjacency has no source tail-call provenance"
    );
    assert!(matches!(
        module.analyze_function(&module.functions[0]),
        Err(AnalysisError::WrongFrameSize {
            expected: 2,
            actual: 1,
            ..
        })
    ));
}

#[test]
fn wait_preserves_a_valid_no_frame_state() {
    let (atom_image, loci) = test_atom_image(&["wait_shape", "run"]);
    let name = loci[0];
    let function_name = loci[1];
    let instructions = vec![
        Instruction::Label { n: 1 },
        Instruction::Wait { start: Label(1) },
    ];
    let mut labels = dreamvm_ir::LabelOffsets::new();
    labels.insert(Label(1), 0);
    let module = DreamModule::with_defaults(
        atom_image,
        name,
        vec![dreamvm_ir::FunctionIr {
            name: function_name,
            arity: 0,
            entry: Label(1),
        }],
        instructions,
        labels,
    );
    let facts = module
        .analyze_function(&module.functions[0])
        .expect("wait is valid without an artificial frame");
    let wait = InstructionOffset::new(1);
    assert_eq!(
        facts
            .instruction(wait)
            .and_then(|instruction| instruction.pre_state())
            .map(|state| state.frame),
        Some(FrameState::NoFrame)
    );
    let resume = facts
        .edges()
        .iter()
        .find(|edge| edge.source == wait)
        .expect("wait has a message-resume edge");
    assert_eq!(resume.target, Some(InstructionOffset::new(0)));
    assert_eq!(resume.transfer.frame, FrameTransfer::Preserve);
}

#[test]
fn static_calls_require_a_canonical_target_with_matching_arity() {
    let (atom_image, loci) = test_atom_image(&["call_shape", "run"]);
    let name = loci[0];
    let function_name = loci[1];
    let instructions = vec![
        Instruction::Label { n: 1 },
        Instruction::CallOnly {
            arity: 1,
            label: Label(1),
        },
    ];
    let mut labels = dreamvm_ir::LabelOffsets::new();
    labels.insert(Label(1), 0);
    let module = DreamModule::with_defaults(
        atom_image,
        name,
        vec![dreamvm_ir::FunctionIr {
            name: function_name,
            arity: 0,
            entry: Label(1),
        }],
        instructions,
        labels,
    );
    assert!(matches!(
        module.analyze_function(&module.functions[0]),
        Err(AnalysisError::InvalidCallTarget {
            target: CallTarget::Local {
                label: Label(1),
                arity: 1,
            },
            ..
        })
    ));
}

#[test]
fn control_flow_rejects_labels_owned_by_another_function() {
    let (atom_image, loci) = test_atom_image(&["nonlocal_shape", "first", "second"]);
    let name = loci[0];
    let first_name = loci[1];
    let second_name = loci[2];
    let functions = vec![
        dreamvm_ir::FunctionIr {
            name: first_name,
            arity: 1,
            entry: Label(1),
        },
        dreamvm_ir::FunctionIr {
            name: second_name,
            arity: 0,
            entry: Label(2),
        },
    ];

    let jump_instructions = vec![
        Instruction::Label { n: 1 },
        Instruction::Jump { label: Label(2) },
        Instruction::Label { n: 2 },
        Instruction::Return,
    ];
    let mut jump_labels = dreamvm_ir::LabelOffsets::new();
    jump_labels.insert(Label(1), 0);
    jump_labels.insert(Label(2), 2);
    let jump_module = DreamModule::with_defaults(
        atom_image.clone(),
        name,
        functions.clone(),
        jump_instructions,
        jump_labels,
    );
    assert!(matches!(
        jump_module.analyze_function(&jump_module.functions[0]),
        Err(AnalysisError::NonLocalControlTarget {
            instruction,
            label: Label(2),
        }) if instruction == InstructionOffset::new(1)
    ));

    let branch_instructions = vec![
        Instruction::Label { n: 1 },
        Instruction::IsInteger {
            fail: Label(2),
            src: Operand::Register(Register::X(0)),
        },
        Instruction::Return,
        Instruction::Label { n: 2 },
        Instruction::Return,
    ];
    let mut branch_labels = dreamvm_ir::LabelOffsets::new();
    branch_labels.insert(Label(1), 0);
    branch_labels.insert(Label(2), 3);
    let branch_module = DreamModule::with_defaults(
        atom_image,
        name,
        functions,
        branch_instructions,
        branch_labels,
    );
    assert!(matches!(
        branch_module.analyze_function(&branch_module.functions[0]),
        Err(AnalysisError::NonLocalControlTarget {
            instruction,
            label: Label(2),
        }) if instruction == InstructionOffset::new(1)
    ));
}

#[test]
fn put_map_assoc_without_validator_proof_retains_exception_outcome() {
    let (atom_image, loci) = test_atom_image(&["map_shape", "run"]);
    let name = loci[0];
    let function_name = loci[1];
    let instructions = vec![
        Instruction::Label { n: 1 },
        Instruction::PutMapAssoc {
            fail: Label::NO_FAIL,
            src: Operand::Register(Register::X(0)),
            dst: Register::X(0),
            live: 1,
            pairs: Vec::new(),
        },
        Instruction::Return,
    ];
    let mut labels = dreamvm_ir::LabelOffsets::new();
    labels.insert(Label(1), 0);
    let module = DreamModule::with_defaults(
        atom_image,
        name,
        vec![dreamvm_ir::FunctionIr {
            name: function_name,
            arity: 1,
            entry: Label(1),
        }],
        instructions,
        labels,
    );
    let facts = module
        .analyze_function(&module.functions[0])
        .expect("put_map_assoc analyzes conservatively");
    let map = InstructionOffset::new(1);
    let outcomes: Vec<_> = facts
        .edges()
        .iter()
        .filter(|edge| edge.source == map)
        .collect();
    assert_eq!(outcomes.len(), 2);
    assert!(
        outcomes
            .iter()
            .any(|edge| matches!(edge.kind, ControlFlowEdgeKind::FallThrough))
    );
    assert!(
        outcomes
            .iter()
            .any(|edge| matches!(edge.kind, ControlFlowEdgeKind::ExceptionEscape))
    );
    assert!(
        facts
            .instruction(map)
            .expect("map facts exist")
            .effects()
            .iter()
            .any(|effect| matches!(effect.kind, SemanticEffectKind::Raise(RaiseEffect::May)))
    );
}

#[test]
fn bif0_has_no_opaque_statepoint_or_exception_outcome() {
    let (atom_image, loci) = test_atom_image(&["bif0_shape", "run", "erlang", "self"]);
    let name = loci[0];
    let function_name = loci[1];
    let erlang = loci[2];
    let self_name = loci[3];
    let instructions = vec![
        Instruction::Label { n: 1 },
        Instruction::Bif0 {
            dest: ExtFunc::new(erlang, self_name, 0),
            dst: Register::X(0),
        },
        Instruction::Return,
    ];
    let mut labels = dreamvm_ir::LabelOffsets::new();
    labels.insert(Label(1), 0);
    let module = DreamModule::with_defaults(
        atom_image,
        name,
        vec![dreamvm_ir::FunctionIr {
            name: function_name,
            arity: 0,
            entry: Label(1),
        }],
        instructions,
        labels,
    );
    let facts = module
        .analyze_function(&module.functions[0])
        .expect("bif0 is an infallible direct operation");
    let bif = InstructionOffset::new(1);
    let outcomes: Vec<_> = facts
        .edges()
        .iter()
        .filter(|edge| edge.source == bif)
        .collect();
    assert_eq!(outcomes.len(), 1);
    assert!(matches!(outcomes[0].kind, ControlFlowEdgeKind::FallThrough));
    let instruction = facts.instruction(bif).expect("bif0 facts exist");
    assert!(instruction.liveness_inputs().is_empty());
    assert!(
        instruction
            .effects()
            .iter()
            .all(|effect| !matches!(effect.kind, SemanticEffectKind::Raise(_)))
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
fn incompatible_reachable_frame_join_is_not_pruned() {
    let (atom_image, loci) = test_atom_image(&["join_shape", "run"]);
    let name = loci[0];
    let function_name = loci[1];
    let instructions = vec![
        Instruction::Label { n: 1 },
        Instruction::IsInteger {
            fail: Label(3),
            src: Operand::Register(Register::X(0)),
        },
        Instruction::Allocate {
            stack_need: 1,
            live: 1,
        },
        Instruction::Jump { label: Label(4) },
        Instruction::Label { n: 3 },
        Instruction::Jump { label: Label(4) },
        Instruction::Label { n: 4 },
        Instruction::Return,
    ];
    let mut labels = dreamvm_ir::LabelOffsets::new();
    labels.insert(Label(1), 0);
    labels.insert(Label(3), 4);
    labels.insert(Label(4), 6);
    let module = DreamModule::with_defaults(
        atom_image,
        name,
        vec![dreamvm_ir::FunctionIr {
            name: function_name,
            arity: 1,
            entry: Label(1),
        }],
        instructions,
        labels,
    );
    assert!(matches!(
        module.analyze_function(&module.functions[0]),
        Err(AnalysisError::IncompatibleJoin {
            target
        }) if target == InstructionOffset::new(6)
    ));
}

#[test]
fn lowered_real_fixture_functions_have_supported_facts_or_exact_terminal_rejection() {
    let mut analyzed_modules = 0usize;
    let mut analyzed_functions = 0usize;
    let mut failures = Vec::new();
    let mut unresolved_tail_calls = Vec::new();
    let mut unresolved_bs_match = Vec::new();
    let mut proven_catch_end_sites = 0usize;
    let mut shared_terminal_rejection_seen = false;

    for &name in dreamvm_test_fixtures::list_fixtures() {
        let module = parse_beam(dreamvm_test_fixtures::fixture_bytes(name))
            .unwrap_or_else(|error| panic!("{name}.beam must parse: {error}"));
        let Ok(lowered) = lower(&module, &make_bif_table()) else {
            continue;
        };
        analyzed_modules += 1;
        for function in &lowered.functions {
            match lowered.analyze_function(function) {
                Ok(facts) => {
                    analyzed_functions += 1;
                    proven_catch_end_sites += facts
                        .instructions()
                        .iter()
                        .flat_map(|instruction| instruction.internal_subsites())
                        .filter(|site| {
                            matches!(
                                site.site().subsite(),
                                InstructionSubsite::CatchEndStacktrace
                                    | InstructionSubsite::CatchEndExitTuple
                            )
                        })
                        .count();
                    for proof in facts.unresolved_outcomes() {
                        let tail_call_instruction = match proof {
                            UnresolvedOutcomeProof::AtomicTailCallDeallocation {
                                tail_call_instruction,
                                ..
                            } => tail_call_instruction,
                            UnresolvedOutcomeProof::FoldedBsMatchUtfCommand { .. } => {
                                panic!(
                                    "pinned OTP fixture contains a folded UTF bs_match command: {proof:?}"
                                )
                            }
                            UnresolvedOutcomeProof::UnprovenBsMatchCommand {
                                gap:
                                    BsMatchProofGap::LivePrefixInitializationUnproven { .. }
                                    | BsMatchProofGap::SitePrerequisite { .. },
                                ..
                            } => {
                                unresolved_bs_match.push((
                                    name,
                                    lowered.atom(function.name).unwrap().as_str().to_owned(),
                                    function.arity,
                                    proof.clone(),
                                ));
                                continue;
                            }
                            UnresolvedOutcomeProof::InternalSitePrerequisiteUnavailable {
                                gap: InternalSiteProofGap::WholeFrameYInitializationUnavailable,
                                ..
                            } => continue,
                            UnresolvedOutcomeProof::UnprovenBsMatchCommand { .. } => {
                                panic!(
                                    "pinned OTP fixture has a malformed bs_match command: {proof:?}"
                                )
                            }
                            UnresolvedOutcomeProof::InternalSitePrerequisiteUnavailable {
                                ..
                            } => {
                                panic!("unexpected internal-site prerequisite gap: {proof:?}")
                            }
                        };
                        let dependent = facts
                            .instruction(*tail_call_instruction)
                            .expect("proof names an instruction in the function");
                        assert!(matches!(
                            dependent.reachability,
                            InstructionReachability::ProofDependent { .. }
                        ));
                        assert_eq!(dependent.term_uses(), &[Register::X(0)]);
                        unresolved_tail_calls.push((
                            name,
                            lowered.atom(function.name).unwrap().as_str().to_owned(),
                            function.arity,
                            proof.clone(),
                        ));
                    }
                }
                Err(error) => {
                    if name == "native_spawn_contract"
                        && lowered.atom(function.name).unwrap().as_str() == "native_graph_contract"
                        && function.arity == 1
                        && let dreamvm_ir::AnalysisError::IncompatibleJoin { target } = &error
                    {
                        // This optional compiler analysis requires one exact
                        // frame at each instruction. OTP shares an X-only
                        // failure terminal after paths with different trims.
                        // Ordinary bytecode execution owns its runtime frame;
                        // accepting partial compiler facts would lose that law.
                        assert!(!shared_terminal_rejection_seen);
                        let range = lowered.function_instruction_range(function).unwrap();
                        assert!(range.contains(&target.index()));
                        let mut terminal = lowered.instructions[target.index()..range.end].iter();
                        assert!(matches!(terminal.next(), Some(Instruction::Label { .. })));
                        let raiser = terminal.find(|instruction| {
                            !matches!(
                                instruction,
                                Instruction::Label { .. } | Instruction::Line { .. }
                            )
                        });
                        let Some(Instruction::Badmatch {
                            src: Operand::Literal(value),
                        }) = raiser
                        else {
                            panic!("expected the shared literal badmatch terminal: {raiser:?}");
                        };
                        let dreamvm_ir::ModuleValue::Atom(atom) = value.as_ref() else {
                            panic!("shared badmatch must preserve its atom literal");
                        };
                        assert_eq!(lowered.atom(*atom).unwrap().as_str(), "false");
                        shared_terminal_rejection_seen = true;
                        continue;
                    }
                    let instruction_offset = match &error {
                        dreamvm_ir::AnalysisError::NonLocalControlTarget {
                            instruction, ..
                        }
                        | dreamvm_ir::AnalysisError::WrongFrameSize { instruction, .. } => {
                            Some(instruction.index())
                        }
                        _ => None,
                    };
                    let instruction =
                        instruction_offset.map(|offset| &lowered.instructions[offset]);
                    let context = instruction_offset.map(|offset| {
                        let start = offset.saturating_sub(5);
                        let end = (offset + 6).min(lowered.instructions.len());
                        &lowered.instructions[start..end]
                    });
                    let function_body = lowered
                        .function_instruction_range(function)
                        .map(|range| &lowered.instructions[range]);
                    failures.push(format!(
                        "{name}:{} / {}: {error}; instruction={instruction:?}; context={context:?}; body={function_body:?}",
                        lowered.atom(function.name).unwrap().as_str(),
                        function.arity
                    ));
                }
            }
        }
    }

    assert!(
        analyzed_modules >= 100,
        "fixture coverage is unexpectedly small"
    );
    assert!(
        analyzed_functions >= 300,
        "function coverage is unexpectedly small"
    );
    assert!(
        shared_terminal_rejection_seen,
        "path-qualified terminal support changed; update its explicit analysis contract"
    );
    assert!(
        failures.is_empty(),
        "semantic analysis rejected real lowered functions:\n{}",
        failures.join("\n")
    );
    assert!(
        !unresolved_bs_match.is_empty(),
        "fixture coverage must exercise fail-closed bs_match prerequisites"
    );
    assert!(
        proven_catch_end_sites >= 2,
        "fixture coverage must exercise proven-safe catch_end subsites"
    );
    assert_eq!(
        unresolved_tail_calls.len(),
        1,
        "unexpected unresolved tail-call proofs"
    );
    let (fixture, function, arity, proof) = &unresolved_tail_calls[0];
    assert_eq!(*fixture, "otp/application_controller");
    assert_eq!(function, "-load/2-fun-0-");
    assert_eq!(*arity, 2);
    assert!(matches!(
        proof,
        UnresolvedOutcomeProof::AtomicTailCallDeallocation {
            deallocate_slots: 2,
            open_slots: 0,
            target: CallTarget::External {
                target,
            },
            ..
        } if target.module.as_str() == "erlang"
            && target.function.as_str() == "throw"
            && target.arity == 1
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
// Map literal lowering: out-of-order keys are sorted by BEAM term order.
//
// `Repr::Map` invariant (docs/crates/dreamvm-bif-maps.md): keys must be
// sorted by `Term::cmp` (BEAM term order) so that binary search and sorted
// merge work correctly.  ETF MAP_EXT is insertion-ordered, so literal maps
// from .beam files arrive in wire order.  The lowering pass must sort them.
// ---------------------------------------------------------------------------

#[test]
fn map_literal_preserves_exact_litt_root_before_activation() {
    use std::str::FromStr;

    // Build a map literal with keys in reverse alphabetical order:
    //   #{zebra => 1, aardvark => 2}
    // Portable lowering preserves this exact LitT root and its physical pair
    // order. Runtime map activation owns semantic ordering.
    let aardvark = erly_symbols::Atom::from_str("aardvark").unwrap();
    let zebra = erly_symbols::Atom::from_str("zebra").unwrap();

    let etf_map = erly_etf::Term::Map(vec![
        (
            erly_etf::Term::Atom(zebra.clone()),
            erly_etf::Term::SmallInteger(1),
        ),
        (
            erly_etf::Term::Atom(aardvark.clone()),
            erly_etf::Term::SmallInteger(2),
        ),
    ]);

    let mut module = one_function_module(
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
                    DisasmOperand::Literal {
                        index: dreamvm_loader::LiteralIndex::new(0),
                        value: etf_map.clone(),
                    },
                    DisasmOperand::XReg(0),
                ],
            ),
            instr(opcode("return", 19, 0), vec![]),
        ],
    );
    module.literal_image = dreamvm_loader::PortableModuleLiteralImage::new(vec![etf_map.clone()]);

    let dm = lower(&module, &make_bif_table()).expect("lower must succeed");

    let move_instr = dm
        .instructions
        .iter()
        .find(|i| matches!(i, Instruction::Move { .. }))
        .expect("must have a Move instruction");

    if let Instruction::Move { src, .. } = move_instr {
        let Operand::Literal(value) = src else {
            panic!("Move src must be a map literal, got {src:?}");
        };
        assert_eq!(
            portable_etf(&dm, value.as_ref()),
            Some(&etf_map),
            "lowering must preserve the exact LitT root and its physical pair order"
        );
    }
}

// ---------------------------------------------------------------------------
// Real fixture: BigInt ETF literal lowers without crashing the loader.
//
// `bignum_literal:pair/0` returns `{1 bsl 100, -(1 bsl 200)}`. That tuple is
// too large for inline integer operands, so OTP emits it into the LitT chunk
// as an ETF term carrying SMALL_BIG_EXT / LARGE_BIG_EXT entries. Before the
// the portable BigInt carrier existed, lowering this module rejected the
// valid `.beam` instead of retaining its exact LitT root.
//
// OTP source: erts/emulator/beam/external.c:4441-4480.
// ---------------------------------------------------------------------------

#[test]
fn bignum_literal_fixture_lowers_with_correct_value() {
    use num_bigint::BigInt as NumBigInt;

    let bytes = dreamvm_test_fixtures::fixture_bytes("bignum_literal");
    let module = parse_beam(bytes).expect("bignum_literal.beam must parse cleanly");
    let dm = lower(&module, &make_bif_table())
        .expect("bignum_literal.beam must lower without error (E::BigInt literal path)");

    // The `pair/0` body builds `{2^100, -(2^200)}` into x0 via a Move from a
    // tuple literal. Find the Move whose source is that tuple literal and
    // check both bignum elements decoded with the right magnitude and sign.
    let expected_a: NumBigInt = NumBigInt::from(1u8) << 100u32; // 2^100
    let expected_b: NumBigInt = -(NumBigInt::from(1u8) << 200u32); // -(2^200)

    let tuple_lit = dm
        .instructions
        .iter()
        .find_map(|i| match i {
            Instruction::Move {
                src: Operand::Literal(lit),
                ..
            } => match portable_etf(&dm, lit.as_ref()) {
                Some(erly_etf::Term::Tuple(elements)) if elements.len() == 2 => Some(elements),
                _ => None,
            },
            _ => None,
        })
        .expect("must lower a 2-tuple literal holding the two bignums");

    assert_eq!(
        tuple_lit[0],
        etf_bigint(expected_a),
        "first element must be 2^100"
    );
    assert_eq!(
        tuple_lit[1],
        etf_bigint(expected_b),
        "second element must be -(2^200)"
    );
}

// ---------------------------------------------------------------------------
// Real fixture: INLINE wide-integer operand lowers to Repr::BigInt (v0.5 A5).
//
// `bignum_inline:pos/0` returns `1 bsl 100`, which OTP constant-folds into an
// inline `{integer, 2^100}` operand of a `move`. The disassembler yields
// `Operand::BigInteger`, which portable lowering must append as a
// full-precision ETF BigInt. `at_max/0` covers the resident-small boundary and
// `neg/0` covers negative sign preservation.
//
// OTP source: the `i` tag is arbitrary precision (beam_asm:encode/2 ->
// to_bytes/negative_to_bytes; beam_disasm:decode_int -> build_arg).
// ---------------------------------------------------------------------------

#[test]
fn bignum_inline_fixture_lowers_inline_operands_to_bigint() {
    use num_bigint::BigInt as NumBigInt;

    let bytes = dreamvm_test_fixtures::fixture_bytes("bignum_inline");
    let module = parse_beam(bytes).expect("bignum_inline.beam must parse cleanly");
    let dm = lower(&module, &make_bif_table())
        .expect("bignum_inline.beam must lower (Operand::BigInteger path)");

    // Every distinct integer literal moved into a register across all clauses.
    let moved_ints: Vec<&erly_etf::Term> = dm
        .instructions
        .iter()
        .filter_map(|i| match i {
            Instruction::Move {
                src: Operand::Literal(t),
                ..
            } => portable_etf(&dm, t.as_ref()).filter(|term| {
                matches!(
                    term,
                    erly_etf::Term::SmallInteger(_)
                        | erly_etf::Term::Integer(_)
                        | erly_etf::Term::BigInt(_)
                )
            }),
            _ => None,
        })
        .collect();

    let pos = etf_bigint(NumBigInt::from(1u8) << 100u32); // 2^100
    let neg = etf_bigint(-(NumBigInt::from(1u8) << 100u32)); // -(2^100)

    // pos/0 and neg/0 spilled to Operand::BigInteger -> full-precision BigInt.
    assert!(
        moved_ints.iter().any(|t| **t == pos),
        "pos/0 inline literal must lower to 2^100 as Repr::BigInt; got {moved_ints:?}"
    );
    assert!(
        moved_ints.iter().any(|t| **t == neg),
        "neg/0 inline literal must lower to -(2^100) as Repr::BigInt; got {moved_ints:?}"
    );
    // The 2^100 literal must NOT have demoted to a small int.
    assert!(
        matches!(pos, erly_etf::Term::BigInt(_)),
        "sanity: 2^100 does not fit i64, must be a BigInt term"
    );

    // at_max/0 = i64::MAX. After the narrow-Term flip (ADR 0013) the immediate
    // small range is `i61` (`[-2^60, 2^60-1]`), so i64::MAX is outside it and
    // lowers to a value-identical boxed `BigInt` -- exactly as OTP (i60 small)
    // bignums it. The lowered VALUE is i64::MAX either way; the small/big tag is
    // not BEAM-observable.
    let at_max = etf_bigint(NumBigInt::from(i64::MAX));
    assert!(
        moved_ints.iter().any(|t| **t == at_max),
        "i64::MAX must lower to the integer i64::MAX; got {moved_ints:?}"
    );
    let over_max = etf_bigint(NumBigInt::from(i64::MAX) + NumBigInt::from(1u8));
    assert!(
        matches!(over_max, erly_etf::Term::BigInt(_)),
        "sanity: i64::MAX + 1 does not fit i64, must be a BigInt term"
    );
    assert!(
        moved_ints.iter().any(|t| **t == over_max),
        "i64::MAX + 1 must lower to Repr::BigInt; got {moved_ints:?}"
    );
}

// Real fixture: a bs_match tail size past u64 remains loadable.

#[test]
fn huge_tail_fixture_lowers_past_u64_size() {
    let bytes = dreamvm_test_fixtures::fixture_bytes("bs_match_huge_tail");
    let module = parse_beam(bytes).expect("bs_match_huge_tail.beam must parse cleanly");

    let lowered = lower(&module, &make_bif_table())
        .expect("a bs_match size past u64 must lower without rejecting the module");

    let commands = lowered
        .instructions
        .iter()
        .filter_map(|instruction| match instruction {
            Instruction::BsMatch { commands, .. } => Some(commands),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(commands.len(), 4, "fixture carries one site per m_* clause");
    assert_eq!(
        commands
            .iter()
            .map(|commands| &commands[0])
            .collect::<Vec<_>>(),
        [
            &BsMatchCommand::EnsureExactly { stride: 4105 },
            &BsMatchCommand::EnsureExactly {
                stride: 2_147_483_656
            },
            &BsMatchCommand::EnsureExactly {
                stride: 9_223_372_036_854_775_816,
            },
            &BsMatchCommand::NeverMatches,
        ],
        "only 2^64 + 8 is outside the bounded IR count"
    );
    assert!(
        matches!(commands[3][1], BsMatchCommand::Integer { .. }),
        "the structurally decoded suffix remains in IR even though it is unreachable"
    );
}

fn lower_constructed_bs_match_commands(
    items: Vec<DisasmOperand>,
) -> Result<Vec<BsMatchCommand>, IrError> {
    let module = one_function_module(
        "bs_match_wide_counts",
        "run",
        1,
        2,
        vec![
            instr(opcode("label", 1, 1), vec![DisasmOperand::U(1)]),
            instr(
                opcode("func_info", 2, 3),
                vec![
                    DisasmOperand::Atom(Some(Atom::from_utf8(b"bs_match_wide_counts").unwrap())),
                    DisasmOperand::Atom(Some(Atom::from_utf8(b"run").unwrap())),
                    DisasmOperand::U(1),
                ],
            ),
            instr(opcode("label", 1, 1), vec![DisasmOperand::U(2)]),
            instr(
                opcode("bs_match", 182, 3),
                vec![
                    DisasmOperand::Label(3),
                    DisasmOperand::XReg(0),
                    DisasmOperand::List(items),
                ],
            ),
            instr(opcode("return", 19, 0), Vec::new()),
            instr(opcode("label", 1, 1), vec![DisasmOperand::U(3)]),
            instr(opcode("return", 19, 0), Vec::new()),
        ],
    );
    let lowered = lower(&module, &make_bif_table())?;
    Ok(lowered
        .instructions
        .into_iter()
        .find_map(|instruction| match instruction {
            Instruction::BsMatch { commands, .. } => Some(commands),
            _ => None,
        })
        .expect("constructed module contains bs_match"))
}

fn command_atom(name: &str) -> DisasmOperand {
    DisasmOperand::Atom(Some(Atom::from_utf8(name.as_bytes()).unwrap()))
}

fn positive_2pow64() -> erly_etf::BigInt {
    erly_etf::BigInt {
        sign: erly_etf::Sign::Positive,
        digits: vec![0, 0, 0, 0, 0, 0, 0, 0, 1],
    }
}

#[test]
fn every_bs_match_bit_count_position_maps_positive_overflow_to_never_matches() {
    let wide = || DisasmOperand::UOverflow(positive_2pow64());
    let items = vec![
        command_atom("ensure_at_least"),
        wide(),
        DisasmOperand::U(1),
        command_atom("ensure_exactly"),
        wide(),
        command_atom("integer"),
        DisasmOperand::U(0),
        DisasmOperand::Atom(None),
        wide(),
        DisasmOperand::U(1),
        DisasmOperand::XReg(0),
        command_atom("binary"),
        DisasmOperand::U(0),
        DisasmOperand::Atom(None),
        wide(),
        DisasmOperand::U(1),
        DisasmOperand::XReg(0),
        command_atom("=:="),
        DisasmOperand::Atom(None),
        wide(),
        DisasmOperand::Integer(0),
        command_atom("skip"),
        wide(),
    ];
    let commands = lower_constructed_bs_match_commands(items).expect("wide counts remain valid");
    assert_eq!(commands, vec![BsMatchCommand::NeverMatches; 6]);
}

#[test]
fn fixed_bs_match_fields_classify_unrepresentable_bit_products() {
    let positive_u64_max = erly_etf::BigInt {
        sign: erly_etf::Sign::Positive,
        digits: u64::MAX.to_le_bytes().to_vec(),
    };
    let commands = lower_constructed_bs_match_commands(vec![
        command_atom("integer"),
        DisasmOperand::U(0),
        DisasmOperand::Atom(None),
        DisasmOperand::U(u64::MAX),
        DisasmOperand::U(2),
        DisasmOperand::XReg(0),
        command_atom("binary"),
        DisasmOperand::U(0),
        DisasmOperand::Atom(None),
        DisasmOperand::BigInteger(positive_u64_max),
        DisasmOperand::U(2),
        DisasmOperand::XReg(0),
        command_atom("integer"),
        DisasmOperand::U(0),
        DisasmOperand::Atom(None),
        DisasmOperand::Integer(i64::MAX),
        DisasmOperand::U(3),
        DisasmOperand::XReg(0),
        command_atom("binary"),
        DisasmOperand::U(0),
        DisasmOperand::Atom(None),
        DisasmOperand::U(2),
        DisasmOperand::U(8),
        DisasmOperand::XReg(0),
    ])
    .expect("positive fixed sizes remain semantic match outcomes");

    assert_eq!(
        commands,
        vec![
            BsMatchCommand::NeverMatches,
            BsMatchCommand::NeverMatches,
            BsMatchCommand::NeverMatches,
            BsMatchCommand::Binary {
                live: 0,
                flags: BsFieldFlags::default(),
                size: Some(2),
                unit: 8,
                dst: Register::X(0),
            },
        ]
    );
}

#[test]
fn ensure_at_least_does_not_multiply_its_residue_unit() {
    let commands = lower_constructed_bs_match_commands(vec![
        command_atom("ensure_at_least"),
        DisasmOperand::U(u64::MAX),
        DisasmOperand::U(2),
    ])
    .expect("ensure_at_least keeps a fixed bit count and residue unit");

    assert_eq!(
        commands,
        vec![BsMatchCommand::EnsureAtLeast {
            size: u64::MAX,
            unit: 2,
        }]
    );
}

#[test]
fn bs_match_big_integer_counts_distinguish_fit_overflow_and_negative() {
    let positive_u64 = erly_etf::BigInt {
        sign: erly_etf::Sign::Positive,
        digits: vec![0, 0, 0, 0, 0, 0, 0, 0x80],
    };
    let commands = lower_constructed_bs_match_commands(vec![
        command_atom("ensure_exactly"),
        DisasmOperand::BigInteger(positive_u64),
        command_atom("ensure_exactly"),
        DisasmOperand::BigInteger(positive_2pow64()),
    ])
    .expect("positive BigInteger counts classify by their full magnitude");
    assert_eq!(
        commands,
        vec![
            BsMatchCommand::EnsureExactly {
                stride: 1_u64 << 63,
            },
            BsMatchCommand::NeverMatches,
        ]
    );

    let negative = erly_etf::BigInt {
        sign: erly_etf::Sign::Negative,
        digits: vec![1],
    };
    let error = lower_constructed_bs_match_commands(vec![
        command_atom("ensure_exactly"),
        DisasmOperand::BigInteger(negative),
    ])
    .expect_err("negative bit counts remain malformed");
    assert!(matches!(
        error,
        IrError::OperandMismatch { ref reason, .. }
            if reason.contains("ensure_exactly stride") && reason.contains("negative big integer")
    ));
}

#[test]
fn fixed_bs_match_fields_reject_negative_big_integer_sizes() {
    for selector in ["integer", "binary"] {
        let negative = erly_etf::BigInt {
            sign: erly_etf::Sign::Negative,
            digits: vec![1],
        };
        let error = lower_constructed_bs_match_commands(vec![
            command_atom(selector),
            DisasmOperand::U(0),
            DisasmOperand::Atom(None),
            DisasmOperand::BigInteger(negative),
            DisasmOperand::U(1),
            DisasmOperand::XReg(0),
        ])
        .expect_err("a negative fixed field size is malformed");
        assert!(
            matches!(error, IrError::OperandMismatch { ref reason, .. }
                if reason.contains(&format!("{selector} size"))
                    && reason.contains("negative big integer")),
            "{selector} must identify its negative size, got {error:?}"
        );
    }
}

#[test]
fn bs_match_overflow_outside_bit_counts_remains_a_loader_error() {
    let cases = [
        (
            "ensure_at_least unit",
            vec![
                command_atom("ensure_at_least"),
                DisasmOperand::U(1),
                DisasmOperand::UOverflow(positive_2pow64()),
            ],
        ),
        (
            "integer live",
            vec![
                command_atom("integer"),
                DisasmOperand::UOverflow(positive_2pow64()),
                DisasmOperand::Atom(None),
                DisasmOperand::U(1),
                DisasmOperand::U(1),
                DisasmOperand::XReg(0),
            ],
        ),
        (
            "integer dst",
            vec![
                command_atom("integer"),
                DisasmOperand::U(0),
                DisasmOperand::Atom(None),
                DisasmOperand::U(1),
                DisasmOperand::U(1),
                DisasmOperand::UOverflow(positive_2pow64()),
            ],
        ),
        (
            "integer unit",
            vec![
                command_atom("integer"),
                DisasmOperand::U(0),
                DisasmOperand::Atom(None),
                DisasmOperand::U(1),
                DisasmOperand::UOverflow(positive_2pow64()),
                DisasmOperand::XReg(0),
            ],
        ),
        (
            "binary unit",
            vec![
                command_atom("binary"),
                DisasmOperand::U(0),
                DisasmOperand::Atom(None),
                DisasmOperand::U(1),
                DisasmOperand::UOverflow(positive_2pow64()),
                DisasmOperand::XReg(0),
            ],
        ),
        (
            "=:= live placeholder",
            vec![
                command_atom("=:="),
                DisasmOperand::UOverflow(positive_2pow64()),
                DisasmOperand::U(1),
                DisasmOperand::Integer(0),
            ],
        ),
        (
            "=:= value",
            vec![
                command_atom("=:="),
                DisasmOperand::Atom(None),
                DisasmOperand::U(1),
                DisasmOperand::UOverflow(positive_2pow64()),
            ],
        ),
    ];

    for (position, items) in cases {
        let error = lower_constructed_bs_match_commands(items)
            .expect_err("overflow is semantic only at bit-count positions");
        assert!(
            matches!(error, IrError::OperandMismatch { ref reason, .. } if reason.contains(position)),
            "{position} must identify its rejected operand, got {error:?}"
        );
    }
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

// ---------------------------------------------------------------------------
// user_drv.beam lowers without error (bs_skip_utf8 / opcode 139)
//
// user_drv is a kernel stdlib module that uses bs_skip_utf8 (genop.tab:139)
// to scan user input for UTF-8 sequences. Interactive Erlang and Elixir paths
// load this module, so the lowerer must support its opcode set.
//
// Discovery follows `DREAM_OTP_ROOT`, then `erl` on `PATH`. The test skips
// when no reference installation is available; release preflight verifies the
// selected version.
// ---------------------------------------------------------------------------

#[test]
fn user_drv_beam_lowers_without_error() {
    let Some(beam_path) = dreamvm_test_toolchain::OtpInstallation::discover()
        .ok()
        .and_then(|otp| otp.app_ebin("kernel").ok())
        .map(|ebin| ebin.join("user_drv.beam"))
        .filter(|path| path.is_file())
    else {
        eprintln!("SKIP: reference OTP kernel application does not contain user_drv.beam");
        return;
    };

    let bytes = std::fs::read(&beam_path)
        .unwrap_or_else(|e| panic!("failed to read {}: {e}", beam_path.display()));

    let bif_table = BifTable::new();

    let module =
        parse_beam(&bytes).unwrap_or_else(|e| panic!("user_drv.beam must parse cleanly: {e}"));
    lower(&module, &bif_table).unwrap_or_else(|e| {
        panic!("user_drv.beam must lower without error (opcode 139 bs_skip_utf8): {e:?}")
    });
}

// ---------------------------------------------------------------------------
// IR-instruction-count lever (ADR 0018) -- Move-elimination assessment
// ---------------------------------------------------------------------------
//
// ADR 0018 names "IR instruction count (register allocation / Move
// elimination)" as a shovel-ready, stable-Rust, no-new-unsafe interpreter-side
// dispatch lever for the v0.6 Gate-2 perf path: fewer instructions lowered ==
// strictly fewer dispatches, independent of per-dispatch cost.
//
// The assessment finding (this test is its committed, executable form): the
// `.beam` bytecode DREAM lowers carries NO redundant moves for the IR layer to
// eliminate. erlc's own SSA pipeline already does aggressive move/copy
// elimination before bytecode emission -- `beam_ssa_opt` runs `ssa_opt_live`
// (liveness-driven dead-assignment removal) MULTIPLE times (it is even
// re-run "one more time to clean up after the previous"), plus `ssa_opt_cse`
// (common-subexpression) and `ssa_opt_dead`, and the register allocator
// `beam_ssa_pre_codegen` + `beam_trim` downstream. By the time a `move`
// reaches the BEAM bytecode stream it is live: its destination is read before
// being overwritten. OTP source:
// `~/github/erlang/otp/lib/compiler/src/beam_ssa_opt.erl` (the `ssa_opt_live`
// / `ssa_opt_cse` / `ssa_opt_dead` pass list) and `beam_trim.erl`.
//
// Two safety subtleties this test pins, because a future contributor tempted
// to add an elimination pass MUST respect them:
//
//   1. Self-moves (`move X, X`) never appear -- erlc never emits them.
//   2. A "dead destination" (dst re-set before any read) cannot be detected
//      by inspecting an instruction's *named* operand fields alone. Many
//      instructions read X registers IMPLICITLY by BEAM calling/runtime
//      convention without naming them in their typed fields: `Send` reads
//      X(0)/X(1), while apply and fun calls read X argument extents. A naive
//      "does this instruction mention the register?" liveness check reports
//      those reads as absent and flags a LIVE move as dead -- a correctness
//      bug (it would drop a value the next `Send` consumes). The production
//      instruction-facts API is the authority for these reads and writes.
//
// Conclusion: there is no safe Move-elimination work for `dreamvm-ir` to do on
// the real corpus. This test locks that in -- if a loader/erlc change ever
// reintroduces redundant moves, `safe_move_elimination_opportunities` will go
// non-zero and the lever reactivates. The companion
// `detector_fires_on_a_constructed_self_move` proves the detector is not
// vacuous: a genuine `move X, X` IS counted.

/// A block boundary that ends the conservative forward dead-dst scan: a label
/// (a branch target -- the dst may be read on an incoming edge), or an
/// instruction with non-linear semantic flow. Frame-shape changes remain
/// boundaries because the same Y index names a different logical slot across
/// them.
fn ends_dead_dst_scan(ins: &Instruction) -> bool {
    !matches!(ins.flow(), InstructionFlow::FallThrough)
        || matches!(
            ins,
            Instruction::Label { .. }
                | Instruction::Allocate { .. }
                | Instruction::AllocateHeap { .. }
                | Instruction::Deallocate { .. }
                | Instruction::Trim { .. }
        )
}

/// Count provably-safe Move-elimination opportunities in a lowered stream:
///   - self-moves (`move R, R`), and
///   - dead-destination moves: `move _, D` where, before D is read, D is
///     re-assigned by a later `move _, D` whose source does not read D --
///     scanned only within a straight-line window and bailing conservatively
///     at any block boundary.
fn safe_move_elim_opportunities(instrs: &[Instruction]) -> usize {
    let mut count = 0usize;
    for (i, ins) in instrs.iter().enumerate() {
        let Instruction::Move { src, dst } = ins else {
            continue;
        };
        // self-move
        if matches!(src, Operand::Register(r) if r == dst) {
            count += 1;
            continue;
        }
        for next in &instrs[i + 1..] {
            if ends_dead_dst_scan(next) {
                break;
            }
            let mut used = false;
            next.visit_term_register_uses(&mut |register| used |= register == *dst);
            if used {
                break;
            }
            let mut defined = false;
            next.visit_term_register_defs(&mut |register| defined |= register == *dst);
            if defined {
                count += 1;
                break;
            }
        }
    }
    count
}

#[test]
fn safe_move_elimination_opportunities_are_zero_on_the_real_corpus() {
    // Walk every committed `.beam` fixture, lower it, and assert the lowered
    // stream contains zero provably-safe Move-elimination opportunities. This
    // is the executable form of the ADR-0018 assessment: erlc has already
    // eliminated the redundant moves upstream, so the IR layer has no safe
    // instruction-count win here. A non-zero count means a loader/erlc change
    // reintroduced redundant moves and the lever is worth revisiting.
    let dir =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../dreamvm-test-fixtures/fixtures");
    let mut entries: Vec<_> = std::fs::read_dir(&dir)
        .expect("fixtures dir must exist")
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| p.extension().map(|x| x == "beam").unwrap_or(false))
        .collect();
    entries.sort();
    assert!(
        entries.len() >= 100,
        "expected the full fixture corpus (>=100 .beam files), got {}",
        entries.len()
    );

    let mut total_moves = 0usize;
    let mut total_opportunities = 0usize;
    let mut offenders: Vec<String> = Vec::new();
    for path in &entries {
        let bytes = std::fs::read(path).unwrap();
        let Ok(module) = parse_beam(&bytes) else {
            continue; // a non-module .beam (corpus seed); skip
        };
        let Ok(dm) = lower(&module, &make_bif_table()) else {
            continue;
        };
        total_moves += dm
            .instructions
            .iter()
            .filter(|i| matches!(i, Instruction::Move { .. }))
            .count();
        let n = safe_move_elim_opportunities(&dm.instructions);
        if n > 0 {
            offenders.push(format!(
                "{}: {n}",
                path.file_name().unwrap().to_string_lossy()
            ));
        }
        total_opportunities += n;
    }

    assert!(
        total_moves > 1000,
        "sanity: the corpus must carry a substantial Move population; got {total_moves}"
    );
    assert_eq!(
        total_opportunities, 0,
        "ADR-0018 IR-instruction-count assessment regressed: found safe \
         Move-elimination opportunities in {total_moves} corpus moves \
         (offenders: {offenders:?}). erlc normally eliminates these upstream; \
         a non-zero count means redundant moves reappeared and the lever is \
         worth a (carefully safe) elimination pass. See the module-level note."
    );
}

#[test]
fn detector_fires_on_a_constructed_self_move() {
    use std::str::FromStr;
    // Prove the assessment test is not vacuous: lower a function that ends in
    // a genuine self-move (`move X(0), X(0)`) -- which erlc never emits but we
    // can construct -- and confirm the detector counts exactly one
    // opportunity. If this ever stops firing, the corpus test above is
    // silently passing for the wrong reason.
    let module = one_function_module(
        "m",
        "f",
        0,
        1,
        vec![
            instr(
                opcode("func_info", 2, 3),
                vec![
                    DisasmOperand::Atom(Some(Atom::from_str("m").unwrap())),
                    DisasmOperand::Atom(Some(Atom::from_str("f").unwrap())),
                    DisasmOperand::U(0),
                ],
            ),
            instr(opcode("label", 1, 1), vec![DisasmOperand::U(1)]),
            // The self-move: move X(0) -> X(0).
            instr(
                opcode("move", 64, 2),
                vec![DisasmOperand::XReg(0), DisasmOperand::XReg(0)],
            ),
            instr(opcode("return", 19, 0), vec![]),
        ],
    );
    let dm = lower(&module, &make_bif_table()).unwrap();
    assert_eq!(
        safe_move_elim_opportunities(&dm.instructions),
        1,
        "the detector must count the constructed self-move; if it does not, \
         the corpus assessment is vacuous"
    );
}

// ---------------------------------------------------------------------------
// Stack-frame file resolution -- OTP's `{file, _}` slot naming
//
// OTP names a frame's `{file, _}` slot two different ways
// (`beam_file.c::beamfile_read_line` + `utils.c::erts_build_mfa_item`):
//
//   * The module's own source (`LineFile::Source`, wire fname index 0) is
//     ALWAYS the implicit `<module>.erl` -- the `CInf` `source` path is never
//     consulted -- so `lists` (built from `/buildroot/.../lists.erl`) reports
//     `{file, "lists.erl"}`.
//   * A NAMED file (`LineFile::Named`, an `-include`d header or an escript /
//     absolute-path build's primary entry) is rendered VERBATIM, directory
//     component intact.
//
// The lowering distinguishes them by membership in `line_table.files` (the
// verbatim named set). These two tests pin both arms; a regression to the old
// unconditional-basename behaviour reds the named-verbatim case.
// ---------------------------------------------------------------------------

/// Build a one-function module whose single covered instruction has source
/// location `(file, line)`, with `named_files` as the `Line` chunk's named-file
/// list. The body is `label / func_info / label / line / return`.
fn one_line_module(
    module_name: &str,
    func_name: &str,
    file: &str,
    line: u32,
    named_files: Vec<String>,
) -> dreamvm_loader::ModuleRepr {
    use erly_beam_disasm::SourceLocation;
    use erly_beam_format::LineTable;
    use std::str::FromStr;

    let line_instr = DisasmInstruction {
        op: opcode("line", 153, 1),
        args: vec![DisasmOperand::U(1)],
        location: Some(SourceLocation {
            file: file.into(),
            line,
        }),
    };

    let mut module = one_function_module(
        module_name,
        func_name,
        0,
        2,
        vec![
            instr(opcode("label", 1, 1), vec![DisasmOperand::U(1)]),
            instr(
                opcode("func_info", 2, 3),
                vec![
                    DisasmOperand::Atom(Some(Atom::from_str(module_name).unwrap())),
                    DisasmOperand::Atom(Some(Atom::from_str(func_name).unwrap())),
                    DisasmOperand::U(0),
                ],
            ),
            instr(opcode("label", 1, 1), vec![DisasmOperand::U(2)]),
            line_instr,
            instr(opcode("return", 19, 0), vec![]),
        ],
    );
    // Only `files` is consulted by the frame-file resolver; the other fields
    // are inert here.
    module.line_table = Some(LineTable {
        version: 0,
        flags: 0,
        num_instr: 1,
        files: named_files,
        entries: vec![],
    });
    module
}

/// Resolve the `{file, _}` the lowered module reports for its sole `line`
/// marker. Panics if no location was recorded.
fn frame_file(dm: &DreamModule) -> String {
    // The `line` marker is lowered to an `Instruction::Line`; its location is
    // the most-recent-at-or-before any later IP. Walk to the first `Line`
    // instruction's IP and read the resolved file there.
    let line_ip = dm
        .instructions
        .iter()
        .position(|ir| matches!(ir, Instruction::Line { .. }))
        .expect("a Line instruction must be present");
    dm.location_at_ip(line_ip)
        .expect("the Line marker must resolve to a location")
        .file
}

/// A `LineFile::Named` fname literal carrying an absolute path is kept VERBATIM,
/// directory component intact -- matching OTP's `erts_build_mfa_item`, which
/// emits `fname_ptr[file]` unchanged. This is the case the old unconditional
/// basename-stripping got wrong (an escript at `/tmp/foo.escript`, or an
/// absolute-path `-include`, reported the bare basename and diverged).
#[test]
fn named_line_file_is_kept_verbatim_with_directory() {
    let module = one_line_module(
        "m",
        "f",
        "/tmp/inc/foo.hrl",
        3,
        vec!["/tmp/inc/foo.hrl".to_string()],
    );
    let dm = lower(&module, &make_bif_table()).expect("lower must succeed");
    assert_eq!(
        frame_file(&dm),
        "/tmp/inc/foo.hrl",
        "a named-file fname literal must be emitted verbatim (OTP keeps the \
         full path); a basename-stripping regression would yield \"foo.hrl\""
    );
}

/// The module's own source (`LineFile::Source`) -- the resolved file is the
/// `CInf` `source`, which is NOT in `line_table.files` -- collapses to the
/// implicit `<module>.erl`, even when the `CInf` source was a full build path.
/// Mirrors OTP, where a module built from `/buildroot/.../lists.erl` still
/// reports `{file, "lists.erl"}`.
#[test]
fn source_line_file_collapses_to_module_dot_erl() {
    // The resolved file is a full build path (a `LineFile::Source` entry, so it
    // is NOT among the named files), exactly as the `CInf` source would supply.
    let module = one_line_module(
        "lists",
        "nth_1",
        "/buildroot/otp/lib/stdlib/src/lists.erl",
        322,
        vec![],
    );
    let dm = lower(&module, &make_bif_table()).expect("lower must succeed");
    assert_eq!(
        frame_file(&dm),
        "lists.erl",
        "the module's own source must collapse to <module>.erl regardless of \
         the CInf source path (OTP never names the frame with the build path)"
    );
}

// ---------------------------------------------------------------------------
// Line-debugger marker retention (executable_line / debug_line)
// ---------------------------------------------------------------------------

/// Collect the module's breakpoint sites as OTP's `erl_debugger:breakpoints/1`
/// shape: `(function name, arity) -> sorted, de-duplicated lines`.
fn breakpoint_map(module: &DreamModule) -> std::collections::BTreeMap<(String, u32), Vec<u32>> {
    let mut out: std::collections::BTreeMap<(String, u32), Vec<u32>> = module
        .functions
        .iter()
        .map(|f| {
            (
                (module.atom(f.name).unwrap().as_str().to_owned(), f.arity),
                Vec::new(),
            )
        })
        .collect();
    for (function, line) in module.breakpoint_lines.entries() {
        let f = &module.functions[function as usize];
        out.entry((module.atom(f.name).unwrap().as_str().to_owned(), f.arity))
            .or_default()
            .push(line);
    }
    for lines in out.values_mut() {
        lines.sort_unstable();
        lines.dedup();
    }
    out
}

#[test]
fn debug_line_markers_build_the_breakpoint_line_table() {
    // `erlc +beam_debug_info` output. Differential oracle, OTP 29.0.5 with
    // `erl +D`:
    //
    //   erl_debugger:breakpoints(debug_line_target) ->
    //     {ok, #{{classify,1} => #{5 => false, 7 => false,
    //                              9 => false, 11 => false},
    //            {fib,1}      => #{21 => false, 22 => false, 23 => false},
    //            {module_info,0} => #{}, {module_info,1} => #{},
    //            {run,0}      => #{26 => false, 27 => false},
    //            {sum_list,1} => #{14 => false},
    //            {sum_list,2} => #{17 => false, 19 => false}}}
    //
    // The function-head lines (4, 13, 16, 21, 25) carry `entry`-kind
    // `debug_line` markers, which OTP deletes at load and DREAM does not record
    // -- 21 appears only because `fib(0)` shares its line with fib/1's head and
    // also carries a `line`-kind marker.
    let module = lower_fixture("debug_line_compiled");
    let expected: std::collections::BTreeMap<(String, u32), Vec<u32>> = [
        (("classify".to_owned(), 1), vec![5, 7, 9, 11]),
        (("fib".to_owned(), 1), vec![21, 22, 23]),
        (("module_info".to_owned(), 0), vec![]),
        (("module_info".to_owned(), 1), vec![]),
        (("run".to_owned(), 0), vec![26, 27]),
        (("sum_list".to_owned(), 1), vec![14]),
        (("sum_list".to_owned(), 2), vec![17, 19]),
    ]
    .into_iter()
    .collect();
    assert_eq!(breakpoint_map(&module), expected);
}

#[test]
fn executable_line_markers_are_locations_but_not_breakpoint_sites() {
    // `cover:compile_beam/1` output. OTP's loader records an `executable_line`
    // in the module's line table (jit/asm_load.c `op_executable_line_II`) but
    // never as a line-breakpoint site, so
    // `erl_debugger:breakpoint(cover_target, 5, true)` answers
    // `{error, {unsupported, 5}}` -- "the line exists, but no breakpoint can go
    // there" -- where the same call on the plain-`erlc` build answers
    // `{error, {badkey, 5}}`.
    let cover = lower_fixture("cover_compiled");
    assert!(
        cover.breakpoint_lines.is_empty(),
        "cover instrumentation contributes no breakpoint sites"
    );
    for line in [5, 7, 9, 11, 14, 17, 19, 22] {
        assert!(
            cover.line_map.contains_line(line),
            "cover_target line {line} must be in the location table"
        );
    }
    // Every function is still present, with an empty breakpoint set.
    assert!(breakpoint_map(&cover).values().all(Vec::is_empty));
}

#[test]
fn a_module_without_debug_info_has_no_breakpoint_sites() {
    // The uninstrumented build of the same source: `classify/1`'s body lines
    // never reach the location table at all (no `line` marker is emitted for a
    // clause that cannot raise), which is why OTP answers `{badkey, 5}` rather
    // than `{unsupported, 5}`.
    let plain = lower_fixture("factorial");
    assert!(plain.breakpoint_lines.is_empty());
}
