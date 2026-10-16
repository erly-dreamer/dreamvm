//! Literal lowering: map-literal ordering, bignum literals and operands, and
//! bs_match size overflow.

use dreamvm_ir::{BsFieldFlags, BsMatchCommand, Instruction, IrError, Operand, Register, lower};
use dreamvm_loader::{Operand as DisasmOperand, parse_beam};
use erly_symbols::Atom;
use support::{instr, opcode};

mod support;
use support::lowering::{make_bif_table, one_function_module, portable_etf};

fn etf_bigint(value: num_bigint::BigInt) -> erly_etf::Term {
    let (sign, digits) = value.to_bytes_le();
    let sign = match sign {
        num_bigint::Sign::Minus => erly_etf::Sign::Negative,
        num_bigint::Sign::NoSign | num_bigint::Sign::Plus => erly_etf::Sign::Positive,
    };
    erly_etf::Term::BigInt(erly_etf::BigInt { sign, digits })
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
