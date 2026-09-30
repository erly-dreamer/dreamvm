//! Real-BEAM differential for sequential `get_map_elements` settlement.

use std::process::Command;

#[cfg(feature = "term-heap-kernel-migration")]
use std::sync::Arc;

#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_bif_traits::{
    BifArgs, BifCostModel, BifRegistration, ExceptionSpec, NativeCall, NativeOutcome,
};
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_bif_traits::BifVisibility;
use dreamvm_ir::{DreamModule, Instruction, lower};
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_process::SpawnOpts;
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_sched::{RunResult, Scheduler, SchedulerExitReason};
use dreamvm_term::BifResolver;
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_term::Term;
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_term::{OwnedTerm, OwnedTermVisitEvent, OwnedTermVisitor};
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_test_harness::Harness;
use erly_etf::{BigInt as EtfBigInt, BitBinary as EtfBitBinary, Sign as EtfSign, Term as EtfTerm};
use erly_symbols::{Atom, Pid as ErlPid, Ref as ErlRef};

const FIXTURE: &str = "map_ops_test";
const SEQUENTIAL_FIXTURE: &str = "get_map_elements_sequential";
const BITSTRING_BADARG_FIXTURE: &str = "bitstring_badarg";
#[cfg(not(feature = "term-heap-kernel-migration"))]
const NATIVE_RECORD_FIXTURE: &str = "native_records";
const OTP_MAX_BIGNUM_BITS: usize = 65_535 * 64;
#[cfg(feature = "term-heap-kernel-migration")]
const DRIVE_BUDGET: usize = 100_000;

#[cfg(feature = "term-heap-kernel-migration")]
fn fixture_bif_table() -> BifTable {
    fn unexpected_fixture_bif<'call>(
        call: &mut NativeCall<'call>,
        _args: BifArgs<'call>,
    ) -> NativeOutcome<'call> {
        call.raise(ExceptionSpec::Badarg)
            .expect("the fixture-only selected terminal installs")
    }

    let mut table = BifTable::new();
    table.extend_process_bif_resolver();
    let list_to_atom = table
        .resolve_bif(
            &Atom::from_utf8(b"erlang").expect("erlang atom"),
            &Atom::from_utf8(b"list_to_atom").expect("list_to_atom atom"),
            1,
        )
        .expect("selected list_to_atom/1 process provider");
    assert!(
        table.process_bif_index(list_to_atom).is_some(),
        "selected list_to_atom proof must use the process-qualified production provider",
    );
    assert!(
        table
            .resolve_bif(
                &Atom::from_utf8(b"erlang").expect("erlang atom"),
                &Atom::from_utf8(b"hd").expect("hd atom"),
                1,
            )
            .is_some(),
        "selected hd proof must use the production provider, not the fixture fallback",
    );
    assert!(
        table
            .resolve_bif(
                &Atom::from_utf8(b"erlang").expect("erlang atom"),
                &Atom::from_utf8(b"tl").expect("tl atom"),
                1,
            )
            .is_some(),
        "selected tl proof must use the production provider, not the fixture fallback",
    );
    assert!(
        table
            .resolve_bif(
                &Atom::from_utf8(b"erlang").expect("erlang atom"),
                &Atom::from_utf8(b"tuple_size").expect("tuple_size atom"),
                1,
            )
            .is_some(),
        "selected tuple_size proof must use the production provider, not the fixture fallback",
    );
    assert!(
        table
            .resolve_bif(
                &Atom::from_utf8(b"erlang").expect("erlang atom"),
                &Atom::from_utf8(b"map_size").expect("map_size atom"),
                1,
            )
            .is_some(),
        "selected map_size proof must use the production provider, not the fixture fallback",
    );
    assert!(
        table
            .resolve_bif(
                &Atom::from_utf8(b"erlang").expect("erlang atom"),
                &Atom::from_utf8(b"element").expect("element atom"),
                2,
            )
            .is_some(),
        "selected element proof must use the production provider, not the fixture fallback",
    );
    assert!(
        table
            .resolve_bif(
                &Atom::from_utf8(b"erlang").expect("erlang atom"),
                &Atom::from_utf8(b"byte_size").expect("byte_size atom"),
                1,
            )
            .is_some(),
        "selected byte_size proof must use the production provider, not the fixture fallback",
    );
    assert!(
        table
            .resolve_bif(
                &Atom::from_utf8(b"erlang").expect("erlang atom"),
                &Atom::from_utf8(b"bit_size").expect("bit_size atom"),
                1,
            )
            .is_some(),
        "selected bit_size proof must use the production provider, not the fixture fallback",
    );
    for (module, function, arity) in [
        ("erlang", "binary_part", 2),
        ("erlang", "binary_part", 3),
        ("binary", "part", 2),
        ("binary", "part", 3),
    ] {
        assert!(
            table
                .resolve_bif(&Atom::known(module), &Atom::known(function), arity)
                .is_some(),
            "selected {module}:{function}/{arity} proof must use the production provider, not the fixture fallback",
        );
    }
    assert!(
        table
            .resolve_bif(
                &Atom::from_utf8(b"erlang").expect("erlang atom"),
                &Atom::from_utf8(b"is_binary").expect("is_binary atom"),
                1,
            )
            .is_some(),
        "selected is_binary proof must use the production provider, not the fixture fallback",
    );
    assert!(
        table
            .resolve_bif(
                &Atom::from_utf8(b"erlang").expect("erlang atom"),
                &Atom::from_utf8(b"not").expect("not atom"),
                1,
            )
            .is_some(),
        "selected not proof must use the production provider, not the fixture fallback",
    );
    assert!(
        table
            .resolve_bif(
                &Atom::from_utf8(b"erlang").expect("erlang atom"),
                &Atom::from_utf8(b"and").expect("and atom"),
                2,
            )
            .is_some(),
        "selected and proof must use the production provider, not the fixture fallback",
    );
    assert!(
        table
            .resolve_bif(
                &Atom::from_utf8(b"erlang").expect("erlang atom"),
                &Atom::from_utf8(b"or").expect("or atom"),
                2,
            )
            .is_some(),
        "selected or proof must use the production provider, not the fixture fallback",
    );
    assert!(
        table
            .resolve_bif(
                &Atom::from_utf8(b"erlang").expect("erlang atom"),
                &Atom::from_utf8(b"is_list").expect("is_list atom"),
                1,
            )
            .is_some(),
        "selected is_list proof must use the production provider, not the fixture fallback",
    );
    for arity in [2, 3] {
        assert!(
            table
                .resolve_bif(
                    &Atom::from_utf8(b"erlang").expect("erlang atom"),
                    &Atom::from_utf8(b"is_record").expect("is_record atom"),
                    arity,
                )
                .is_some(),
            "selected is_record/{arity} proof must use the production provider, not the fixture fallback",
        );
    }
    assert!(
        table
            .resolve_bif(
                &Atom::from_utf8(b"erlang").expect("erlang atom"),
                &Atom::from_utf8(b"is_integer").expect("is_integer atom"),
                1,
            )
            .is_some(),
        "selected is_integer proof must use the production provider, not the fixture fallback",
    );
    assert!(
        table
            .resolve_bif(
                &Atom::from_utf8(b"erlang").expect("erlang atom"),
                &Atom::from_utf8(b"is_number").expect("is_number atom"),
                1,
            )
            .is_some(),
        "selected is_number proof must use the production provider, not the fixture fallback",
    );
    assert!(
        table
            .resolve_bif(
                &Atom::from_utf8(b"erlang").expect("erlang atom"),
                &Atom::from_utf8(b"is_tuple").expect("is_tuple atom"),
                1,
            )
            .is_some(),
        "selected is_tuple proof must use the production provider, not the fixture fallback",
    );
    assert!(
        table
            .resolve_bif(
                &Atom::from_utf8(b"erlang").expect("erlang atom"),
                &Atom::from_utf8(b"is_function").expect("is_function atom"),
                2,
            )
            .is_some(),
        "selected is_function/2 proof must use the production provider, not the fixture fallback",
    );
    assert!(
        table
            .resolve_bif(
                &Atom::from_utf8(b"erlang").expect("erlang atom"),
                &Atom::from_utf8(b"is_integer").expect("is_integer atom"),
                3,
            )
            .is_some(),
        "selected is_integer/3 proof must use the production provider, not the fixture fallback",
    );
    assert!(
        table
            .resolve_bif(
                &Atom::from_utf8(b"erlang").expect("erlang atom"),
                &Atom::from_utf8(b"is_atom").expect("is_atom atom"),
                1,
            )
            .is_some(),
        "selected is_atom proof must use the production provider, not the fixture fallback",
    );
    assert!(
        table
            .resolve_bif(
                &Atom::from_utf8(b"erlang").expect("erlang atom"),
                &Atom::from_utf8(b"is_boolean").expect("is_boolean atom"),
                1,
            )
            .is_some(),
        "selected is_boolean proof must use the production provider, not the fixture fallback",
    );
    assert!(
        table
            .resolve_bif(
                &Atom::from_utf8(b"erlang").expect("erlang atom"),
                &Atom::from_utf8(b"abs").expect("abs atom"),
                1,
            )
            .is_some(),
        "selected abs proof must use the production provider, not the fixture fallback",
    );
    assert!(
        table
            .resolve_bif(
                &Atom::from_utf8(b"erlang").expect("erlang atom"),
                &Atom::from_utf8(b"float").expect("float atom"),
                1,
            )
            .is_some(),
        "selected float proof must use the production provider, not the fixture fallback",
    );
    assert!(
        table
            .resolve_bif(
                &Atom::from_utf8(b"erlang").expect("erlang atom"),
                &Atom::from_utf8(b"floor").expect("floor atom"),
                1,
            )
            .is_some(),
        "selected floor proof must use the production provider, not the fixture fallback",
    );
    assert!(
        table
            .resolve_bif(
                &Atom::from_utf8(b"erlang").expect("erlang atom"),
                &Atom::from_utf8(b"trunc").expect("trunc atom"),
                1,
            )
            .is_some(),
        "selected trunc proof must use the production provider, not the fixture fallback",
    );
    assert!(
        table
            .resolve_bif(
                &Atom::from_utf8(b"erlang").expect("erlang atom"),
                &Atom::from_utf8(b"round").expect("round atom"),
                1,
            )
            .is_some(),
        "selected round proof must use the production provider, not the fixture fallback",
    );
    assert!(
        table
            .resolve_bif(
                &Atom::from_utf8(b"erlang").expect("erlang atom"),
                &Atom::from_utf8(b"-").expect("unary minus atom"),
                1,
            )
            .is_some(),
        "selected unary minus proof must use the production provider, not the fixture fallback",
    );
    assert!(
        table
            .resolve_bif(
                &Atom::from_utf8(b"erlang").expect("erlang atom"),
                &Atom::from_utf8(b"bnot").expect("bnot atom"),
                1,
            )
            .is_some(),
        "selected bnot proof must use the production provider, not the fixture fallback",
    );
    assert!(
        table
            .resolve_bif(
                &Atom::from_utf8(b"erlang").expect("erlang atom"),
                &Atom::from_utf8(b"band").expect("band atom"),
                2,
            )
            .is_some(),
        "selected band proof must use the production provider, not the fixture fallback",
    );
    assert!(
        table
            .resolve_bif(
                &Atom::from_utf8(b"erlang").expect("erlang atom"),
                &Atom::from_utf8(b"bor").expect("bor atom"),
                2,
            )
            .is_some(),
        "selected bor proof must use the production provider, not the fixture fallback",
    );
    assert!(
        table
            .resolve_bif(
                &Atom::from_utf8(b"erlang").expect("erlang atom"),
                &Atom::from_utf8(b"bsl").expect("bsl atom"),
                2,
            )
            .is_some(),
        "selected bsl proof must use the production provider, not the fixture fallback",
    );
    assert!(
        table
            .resolve_bif(
                &Atom::from_utf8(b"erlang").expect("erlang atom"),
                &Atom::from_utf8(b"bsr").expect("bsr atom"),
                2,
            )
            .is_some(),
        "selected bsr proof must use the production provider, not the fixture fallback",
    );
    assert!(
        table
            .resolve_bif(
                &Atom::from_utf8(b"erlang").expect("erlang atom"),
                &Atom::from_utf8(b"bxor").expect("bxor atom"),
                2,
            )
            .is_some(),
        "selected bxor proof must use the production provider, not the fixture fallback",
    );
    assert!(
        table
            .resolve_bif(
                &Atom::from_utf8(b"erlang").expect("erlang atom"),
                &Atom::from_utf8(b"div").expect("div atom"),
                2,
            )
            .is_some(),
        "selected div proof must use the production provider, not the fixture fallback",
    );
    assert!(
        table
            .resolve_bif(
                &Atom::from_utf8(b"erlang").expect("erlang atom"),
                &Atom::from_utf8(b"rem").expect("rem atom"),
                2,
            )
            .is_some(),
        "selected rem proof must use the production provider, not the fixture fallback",
    );
    assert!(
        table
            .resolve_bif(
                &Atom::from_utf8(b"erlang").expect("erlang atom"),
                &Atom::from_utf8(b"is_map_key").expect("is_map_key atom"),
                2,
            )
            .is_some(),
        "selected is_map_key proof must use the production provider, not the fixture fallback",
    );
    assert!(
        table
            .resolve_bif(
                &Atom::from_utf8(b"erlang").expect("erlang atom"),
                &Atom::from_utf8(b"map_get").expect("map_get atom"),
                2,
            )
            .is_some(),
        "selected map_get proof must use the production provider, not the fixture fallback",
    );
    let missing = dreamvm_bif_erlang::CANONICAL_BIFS
        .iter()
        .copied()
        .filter(|&(module, function, arity)| {
            let module = Atom::from_utf8(module.as_bytes()).expect("canonical module atom");
            let function = Atom::from_utf8(function.as_bytes()).expect("canonical function atom");
            table.resolve_bif(&module, &function, arity).is_none()
        })
        .map(|(module, function, arity)| BifRegistration {
            module,
            function,
            arity,
            cost_model: BifCostModel::Constant(1),
            func: unexpected_fixture_bif,
            cost_metadata: dreamvm_bif_traits::BifCostMetadata::legacy(),
            capability: None,
            visibility: BifVisibility::Public,
            native_impl: env!("CARGO_PKG_NAME"),
            origin: module_path!(),
        })
        .collect::<Vec<_>>();
    table.extend_entries(missing);
    table
}

fn etf_atom(name: &str) -> EtfTerm {
    EtfTerm::Atom(Atom::known(name))
}

fn etf_integer(value: i32) -> EtfTerm {
    match value {
        0..=255 => EtfTerm::SmallInteger(value as u8),
        value => EtfTerm::Integer(value),
    }
}

fn etf_power_of_two(bit: usize, negative: bool) -> EtfTerm {
    let mut digits = vec![0; bit / 8 + 1];
    digits[bit / 8] = 1 << (bit % 8);
    EtfTerm::BigInt(EtfBigInt {
        sign: if negative {
            EtfSign::Negative
        } else {
            EtfSign::Positive
        },
        digits,
    })
}

fn etf_power_of_two_plus_low(bit: usize, low: u8) -> EtfTerm {
    let mut term = etf_power_of_two(bit, false);
    let EtfTerm::BigInt(value) = &mut term else {
        unreachable!("a power wider than one byte is an ETF bignum")
    };
    value.digits[0] = low;
    term
}

fn etf_negative_power_of_two_plus_low(bit: usize, low: u8) -> EtfTerm {
    let mut term = etf_power_of_two_plus_low(bit, low);
    let EtfTerm::BigInt(value) = &mut term else {
        unreachable!("a power wider than one byte is an ETF bignum")
    };
    value.sign = EtfSign::Negative;
    term
}

fn etf_power_of_two_minus_one(bit: usize) -> EtfTerm {
    let mut digits = vec![u8::MAX; bit.div_ceil(8)];
    if !bit.is_multiple_of(8) {
        *digits.last_mut().expect("positive width has one digit") = (1 << (bit % 8)) - 1;
    }
    EtfTerm::BigInt(EtfBigInt {
        sign: EtfSign::Positive,
        digits,
    })
}

fn etf_max_bignum(negative: bool) -> EtfTerm {
    EtfTerm::BigInt(EtfBigInt {
        sign: if negative {
            EtfSign::Negative
        } else {
            EtfSign::Positive
        },
        digits: vec![u8::MAX; OTP_MAX_BIGNUM_BITS / 8],
    })
}

fn etf_max_bignum_minus_one() -> EtfTerm {
    let mut value = etf_max_bignum(false);
    let EtfTerm::BigInt(big) = &mut value else {
        unreachable!("the maximum bignum has an ETF bignum representation")
    };
    big.digits[0] -= 1;
    value
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn expected_is_record_small_boundary_badarg(size: EtfTerm) -> EtfTerm {
    let subject = EtfTerm::Tuple(vec![etf_atom("selected_record")]);
    EtfTerm::Tuple(vec![
        etf_atom("error"),
        etf_atom("badarg"),
        EtfTerm::Tuple(vec![
            etf_atom("erlang"),
            etf_atom("is_record"),
            etf_list(vec![subject, etf_atom("selected_record"), size]),
            etf_atom("erl_erts_errors"),
        ]),
    ])
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn expected_is_record_small_boundary_rows() -> EtfTerm {
    etf_list(vec![
        etf_ok(etf_atom("false")),
        etf_ok(etf_atom("false")),
        expected_is_record_small_boundary_badarg(etf_power_of_two(59, false)),
        expected_is_record_small_boundary_badarg(etf_negative_power_of_two_plus_low(59, 1)),
    ])
}

fn expected_is_record_two_badarg(subject: EtfTerm, tag: EtfTerm) -> EtfTerm {
    EtfTerm::Tuple(vec![
        etf_atom("error"),
        etf_atom("badarg"),
        EtfTerm::Tuple(vec![
            etf_atom("erlang"),
            etf_atom("is_record"),
            subject,
            tag,
            etf_atom("erl_erts_errors"),
        ]),
    ])
}

fn expected_is_record_three_badarg(subject: EtfTerm, tag: EtfTerm, third: EtfTerm) -> EtfTerm {
    EtfTerm::Tuple(vec![
        etf_atom("error"),
        etf_atom("badarg"),
        EtfTerm::Tuple(vec![
            etf_atom("erlang"),
            etf_atom("is_record"),
            subject,
            tag,
            third,
            etf_atom("erl_erts_errors"),
        ]),
    ])
}

fn expected_is_record_rows() -> EtfTerm {
    let weak = EtfTerm::Tuple(vec![etf_atom("selected_tuple")]);
    let exact = EtfTerm::Tuple(vec![
        etf_atom("selected_tuple"),
        EtfTerm::Tuple(vec![etf_atom("nested"), etf_integer(42)]),
    ]);
    let invalid_tag_two = EtfTerm::Tuple(vec![etf_atom("not_an_atom"), etf_integer(2)]);
    let invalid_tag_three = EtfTerm::Tuple(vec![etf_atom("not_an_atom"), etf_integer(3)]);
    let invalid_third = EtfTerm::Tuple(vec![etf_atom("invalid_size"), etf_integer(3)]);
    etf_list(vec![
        etf_ok(etf_atom("true")),
        etf_ok(etf_atom("true")),
        etf_ok(etf_atom("false")),
        etf_ok(etf_atom("true")),
        etf_ok(etf_atom("false")),
        etf_ok(etf_atom("true")),
        etf_ok(etf_atom("false")),
        etf_ok(etf_atom("true")),
        etf_ok(etf_atom("false")),
        expected_is_record_two_badarg(weak, invalid_tag_two),
        expected_is_record_three_badarg(exact.clone(), invalid_tag_three.clone(), etf_integer(2)),
        expected_is_record_three_badarg(
            exact.clone(),
            etf_atom("selected_tuple"),
            invalid_third.clone(),
        ),
        expected_is_record_three_badarg(exact.clone(), invalid_tag_three, invalid_third),
        etf_ok(etf_atom("false")),
        etf_ok(etf_atom("false")),
        expected_is_record_three_badarg(
            exact.clone(),
            etf_atom("selected_tuple"),
            etf_power_of_two(59, false),
        ),
        expected_is_record_three_badarg(
            exact,
            etf_atom("selected_tuple"),
            etf_negative_power_of_two_plus_low(59, 1),
        ),
    ])
}

fn compound_non_integer() -> EtfTerm {
    EtfTerm::Tuple(vec![
        etf_atom("not_integer"),
        EtfTerm::Tuple(vec![etf_atom("nested"), etf_integer(42)]),
    ])
}

fn etf_ok(value: EtfTerm) -> EtfTerm {
    EtfTerm::Tuple(vec![etf_atom("ok"), value])
}

fn etf_list(elements: Vec<EtfTerm>) -> EtfTerm {
    EtfTerm::List {
        elements,
        tail: Box::new(EtfTerm::Nil),
    }
}

fn etf_float(value: f64) -> EtfTerm {
    EtfTerm::Float(erly_etf::EtfFloat::try_from(value).expect("finite fixture float"))
}

fn assert_ok_float_bits(row: &EtfTerm, expected: f64, context: &str) {
    let EtfTerm::Tuple(fields) = row else {
        panic!("{context} must return an ok tuple: {row:?}")
    };
    let [EtfTerm::Atom(ok), EtfTerm::Float(value)] = fields.as_slice() else {
        panic!("{context} must return {{ok, Float}}: {row:?}")
    };
    assert_eq!(ok, &Atom::known("ok"), "{context} must return ok");
    assert_eq!(
        value.value().to_bits(),
        expected.to_bits(),
        "{context} must preserve exact IEEE-754 bits",
    );
}

fn etf_list_rows(value: &EtfTerm) -> &[EtfTerm] {
    let EtfTerm::List { elements, tail } = value else {
        panic!("expected ETF list, got {value:?}")
    };
    assert_eq!(tail.as_ref(), &EtfTerm::Nil, "expected a proper ETF list");
    elements
}

fn hd_compound_head() -> EtfTerm {
    EtfTerm::Tuple(vec![
        etf_atom("compound_head"),
        etf_list(vec![
            etf_integer(1),
            EtfTerm::Tuple(vec![etf_atom("nested"), etf_integer(42)]),
        ]),
        etf_power_of_two(100, false),
    ])
}

fn hd_improper_list() -> EtfTerm {
    EtfTerm::List {
        elements: vec![hd_compound_head()],
        tail: Box::new(EtfTerm::Tuple(vec![
            etf_atom("improper_tail"),
            etf_list(vec![etf_atom("tail_value")]),
        ])),
    }
}

fn expected_hd_badarg(argument: EtfTerm) -> EtfTerm {
    EtfTerm::Tuple(vec![
        etf_atom("error"),
        etf_atom("badarg"),
        EtfTerm::Tuple(vec![
            etf_atom("erlang"),
            etf_atom("hd"),
            argument,
            etf_atom("erl_erts_errors"),
        ]),
    ])
}

fn expected_hd_rows() -> EtfTerm {
    let nonlist = compound_non_integer();
    etf_list(vec![
        etf_ok(etf_atom("first")),
        etf_ok(hd_compound_head()),
        expected_hd_badarg(EtfTerm::Nil),
        expected_hd_badarg(nonlist),
        hd_compound_head(),
        etf_atom("not_hd"),
        etf_atom("not_hd"),
    ])
}

fn tl_compound_tail() -> EtfTerm {
    EtfTerm::Tuple(vec![
        etf_atom("compound_tail"),
        etf_list(vec![
            etf_atom("nested"),
            EtfTerm::Tuple(vec![etf_atom("deep"), etf_integer(42)]),
        ]),
        etf_power_of_two(100, false),
    ])
}

fn tl_improper(tail: EtfTerm) -> EtfTerm {
    EtfTerm::List {
        elements: vec![EtfTerm::Tuple(vec![
            etf_atom("head"),
            etf_list(vec![etf_atom("payload")]),
        ])],
        tail: Box::new(tail),
    }
}

fn expected_tl_badarg(argument: EtfTerm) -> EtfTerm {
    EtfTerm::Tuple(vec![
        etf_atom("error"),
        etf_atom("badarg"),
        EtfTerm::Tuple(vec![
            etf_atom("erlang"),
            etf_atom("tl"),
            argument,
            etf_atom("erl_erts_errors"),
        ]),
    ])
}

fn expected_tl_rows() -> EtfTerm {
    let compound_tail = tl_compound_tail();
    let noncons = compound_non_integer();
    etf_list(vec![
        etf_ok(etf_list(vec![etf_atom("second"), etf_atom("third")])),
        etf_ok(EtfTerm::Nil),
        etf_ok(etf_atom("tail_atom")),
        etf_ok(compound_tail.clone()),
        etf_ok(etf_power_of_two(100, false)),
        expected_tl_badarg(EtfTerm::Nil),
        expected_tl_badarg(noncons),
        compound_tail,
        etf_atom("not_tl"),
        etf_atom("not_tl"),
    ])
}

fn tuple_size_nested_tuple() -> EtfTerm {
    EtfTerm::Tuple(vec![
        etf_atom("outer"),
        EtfTerm::Tuple(vec![
            etf_atom("nested"),
            EtfTerm::Tuple(vec![etf_atom("deep"), etf_power_of_two(100, false)]),
        ]),
        etf_list(vec![etf_atom("tail")]),
    ])
}

fn tuple_size_compound_non_tuple() -> EtfTerm {
    EtfTerm::List {
        elements: vec![etf_atom("not_tuple")],
        tail: Box::new(EtfTerm::Tuple(vec![etf_atom("nested"), etf_integer(42)])),
    }
}

fn expected_tuple_size_badarg(argument: EtfTerm) -> EtfTerm {
    EtfTerm::Tuple(vec![
        etf_atom("error"),
        etf_atom("badarg"),
        EtfTerm::Tuple(vec![
            etf_atom("erlang"),
            etf_atom("tuple_size"),
            argument,
            etf_atom("erl_erts_errors"),
        ]),
    ])
}

fn expected_tuple_size_rows() -> EtfTerm {
    let non_tuple = tuple_size_compound_non_tuple();
    etf_list(vec![
        etf_ok(etf_integer(0)),
        etf_ok(etf_integer(1)),
        etf_ok(etf_integer(3)),
        expected_tuple_size_badarg(non_tuple),
        etf_integer(3),
        etf_atom("not_tuple"),
    ])
}

fn expected_not_badarg(argument: EtfTerm) -> EtfTerm {
    EtfTerm::Tuple(vec![
        etf_atom("error"),
        etf_atom("badarg"),
        EtfTerm::Tuple(vec![
            etf_atom("erlang"),
            etf_atom("not"),
            argument,
            etf_atom("erl_erts_errors"),
        ]),
    ])
}

fn expected_not_rows() -> EtfTerm {
    let compound = compound_non_integer();
    etf_list(vec![
        etf_ok(etf_atom("false")),
        etf_ok(etf_atom("true")),
        expected_not_badarg(etf_atom("ok")),
        expected_not_badarg(etf_atom("undefined")),
        expected_not_badarg(etf_atom("TRUE")),
        expected_not_badarg(compound),
        expected_not_badarg(etf_integer(42)),
        etf_atom("false"),
        etf_atom("true"),
        etf_atom("not_boolean"),
        etf_atom("not_boolean"),
    ])
}

fn expected_and_badarg(left: EtfTerm, right: EtfTerm) -> EtfTerm {
    EtfTerm::Tuple(vec![
        etf_atom("error"),
        etf_atom("badarg"),
        EtfTerm::Tuple(vec![
            etf_atom("erlang"),
            etf_atom("and"),
            left,
            right,
            etf_atom("erl_erts_errors"),
        ]),
    ])
}

fn and_expression_cases() -> Vec<(EtfTerm, EtfTerm)> {
    let compound = compound_non_integer();
    vec![
        (etf_atom("true"), etf_atom("true")),
        (etf_atom("true"), etf_atom("false")),
        (etf_atom("false"), etf_atom("true")),
        (etf_atom("false"), etf_atom("false")),
        (etf_atom("ok"), etf_atom("false")),
        (etf_atom("false"), etf_atom("ok")),
        (compound.clone(), etf_atom("false")),
        (etf_atom("false"), compound),
    ]
}

fn and_guard_cases() -> Vec<(EtfTerm, EtfTerm, EtfTerm)> {
    let compound = compound_non_integer();
    vec![
        (etf_atom("true"), etf_atom("true"), etf_atom("true")),
        (etf_atom("true"), etf_atom("false"), etf_atom("false")),
        (etf_atom("false"), etf_atom("true"), etf_atom("false")),
        (etf_atom("false"), etf_atom("false"), etf_atom("false")),
        (etf_atom("ok"), etf_atom("false"), etf_atom("false")),
        (etf_atom("false"), etf_atom("ok"), etf_atom("false")),
        (compound.clone(), etf_atom("false"), etf_atom("false")),
        (etf_atom("false"), compound, etf_atom("false")),
    ]
}

fn expected_and_rows() -> EtfTerm {
    let compound = compound_non_integer();
    etf_list(vec![
        etf_ok(etf_atom("true")),
        etf_ok(etf_atom("false")),
        etf_ok(etf_atom("false")),
        etf_ok(etf_atom("false")),
        expected_and_badarg(etf_atom("ok"), etf_atom("false")),
        expected_and_badarg(etf_atom("false"), etf_atom("ok")),
        expected_and_badarg(compound.clone(), etf_atom("false")),
        expected_and_badarg(etf_atom("false"), compound),
        etf_atom("true"),
        etf_atom("false"),
        etf_atom("false"),
        etf_atom("false"),
        etf_atom("not_boolean"),
        etf_atom("not_boolean"),
        etf_atom("not_boolean"),
        etf_atom("not_boolean"),
    ])
}

fn expected_or_badarg(left: EtfTerm, right: EtfTerm) -> EtfTerm {
    EtfTerm::Tuple(vec![
        etf_atom("error"),
        etf_atom("badarg"),
        EtfTerm::Tuple(vec![
            etf_atom("erlang"),
            etf_atom("or"),
            left,
            right,
            etf_atom("erl_erts_errors"),
        ]),
    ])
}

fn or_expression_cases() -> Vec<(EtfTerm, EtfTerm)> {
    let compound = compound_non_integer();
    vec![
        (etf_atom("true"), etf_atom("true")),
        (etf_atom("true"), etf_atom("false")),
        (etf_atom("false"), etf_atom("true")),
        (etf_atom("false"), etf_atom("false")),
        (etf_atom("true"), etf_atom("ok")),
        (etf_atom("ok"), etf_atom("true")),
        (etf_atom("false"), etf_atom("ok")),
        (etf_atom("ok"), etf_atom("false")),
        (etf_atom("true"), compound.clone()),
        (compound.clone(), etf_atom("true")),
        (etf_atom("false"), compound.clone()),
        (compound, etf_atom("false")),
    ]
}

fn or_guard_cases() -> Vec<(EtfTerm, EtfTerm, EtfTerm)> {
    let compound = compound_non_integer();
    vec![
        (etf_atom("true"), etf_atom("true"), etf_atom("true")),
        (etf_atom("true"), etf_atom("false"), etf_atom("true")),
        (etf_atom("false"), etf_atom("true"), etf_atom("true")),
        (etf_atom("false"), etf_atom("false"), etf_atom("false")),
        (etf_atom("true"), etf_atom("ok"), etf_atom("true")),
        (etf_atom("ok"), etf_atom("true"), etf_atom("true")),
        (etf_atom("false"), etf_atom("ok"), etf_atom("false")),
        (etf_atom("ok"), etf_atom("false"), etf_atom("false")),
        (etf_atom("true"), compound.clone(), etf_atom("true")),
        (compound, etf_atom("true"), etf_atom("true")),
    ]
}

fn expected_or_rows() -> EtfTerm {
    let compound = compound_non_integer();
    etf_list(vec![
        etf_ok(etf_atom("true")),
        etf_ok(etf_atom("true")),
        etf_ok(etf_atom("true")),
        etf_ok(etf_atom("false")),
        expected_or_badarg(etf_atom("true"), etf_atom("ok")),
        expected_or_badarg(etf_atom("ok"), etf_atom("true")),
        expected_or_badarg(etf_atom("false"), etf_atom("ok")),
        expected_or_badarg(etf_atom("ok"), etf_atom("false")),
        expected_or_badarg(etf_atom("true"), compound.clone()),
        expected_or_badarg(compound.clone(), etf_atom("true")),
        expected_or_badarg(etf_atom("false"), compound.clone()),
        expected_or_badarg(compound, etf_atom("false")),
        etf_atom("true"),
        etf_atom("true"),
        etf_atom("true"),
        etf_atom("false"),
        etf_atom("not_boolean"),
        etf_atom("not_boolean"),
        etf_atom("not_boolean"),
        etf_atom("not_boolean"),
        etf_atom("not_boolean"),
        etf_atom("not_boolean"),
    ])
}

fn is_integer_expression_cases() -> Vec<(EtfTerm, bool)> {
    vec![
        (etf_integer(0), true),
        (etf_integer(17), true),
        (etf_integer(-17), true),
        (etf_power_of_two(59, false), true),
        (etf_power_of_two(80, false), true),
        (etf_power_of_two(80, true), true),
        (etf_float(1.5), false),
        (etf_atom("ok"), false),
        (EtfTerm::Nil, false),
        (etf_list(vec![etf_atom("item")]), false),
        (
            EtfTerm::List {
                elements: vec![etf_atom("head")],
                tail: Box::new(etf_atom("tail")),
            },
            false,
        ),
        (
            EtfTerm::Tuple(vec![etf_atom("tuple"), etf_integer(42)]),
            false,
        ),
        (
            EtfTerm::Map(vec![(etf_atom("key"), etf_atom("value"))]),
            false,
        ),
        (EtfTerm::Binary(vec![1, 2, 3]), false),
        (
            EtfTerm::BitBinary(
                EtfBitBinary::new(vec![0b1010_0000], 3).expect("valid three-bit bitstring"),
            ),
            false,
        ),
    ]
}

fn is_number_expression_cases() -> Vec<(EtfTerm, bool)> {
    vec![
        (etf_integer(0), true),
        (etf_integer(17), true),
        (etf_integer(-17), true),
        (etf_power_of_two(59, false), true),
        (etf_negative_power_of_two_plus_low(59, 1), true),
        (etf_power_of_two(80, false), true),
        (etf_power_of_two(80, true), true),
        (etf_float(1.5), true),
        (etf_float(-0.0), true),
        (etf_atom("ok"), false),
        (etf_atom("true"), false),
        (EtfTerm::Nil, false),
        (etf_list(vec![etf_atom("item")]), false),
        (
            EtfTerm::List {
                elements: vec![etf_atom("head")],
                tail: Box::new(etf_atom("tail")),
            },
            false,
        ),
        (
            EtfTerm::Tuple(vec![etf_atom("tuple"), etf_integer(42)]),
            false,
        ),
        (
            EtfTerm::Map(vec![(etf_atom("key"), etf_atom("value"))]),
            false,
        ),
        (EtfTerm::Binary(vec![1, 2, 3]), false),
        (
            EtfTerm::BitBinary(
                EtfBitBinary::new(vec![0b1010_0000], 3).expect("valid three-bit bitstring"),
            ),
            false,
        ),
    ]
}

fn is_number_guard_cases() -> Vec<(EtfTerm, bool)> {
    vec![
        (etf_power_of_two(80, false), true),
        (etf_float(-0.0), true),
        (
            EtfTerm::Tuple(vec![etf_atom("tuple"), etf_integer(42)]),
            false,
        ),
        (
            EtfTerm::BitBinary(
                EtfBitBinary::new(vec![0b1010_0000], 3)
                    .expect("valid three-bit is_number guard fixture"),
            ),
            false,
        ),
    ]
}

fn is_tuple_expression_cases() -> Vec<(EtfTerm, bool)> {
    let identity_node = Atom::known("identity@fixture");
    vec![
        (EtfTerm::Tuple(vec![]), true),
        (EtfTerm::Tuple(vec![etf_atom("one")]), true),
        (
            EtfTerm::Tuple(vec![
                etf_atom("outer"),
                EtfTerm::Tuple(vec![etf_atom("inner"), etf_integer(42)]),
                etf_list(vec![etf_atom("item")]),
            ]),
            true,
        ),
        (etf_atom("ok"), false),
        (etf_integer(17), false),
        (etf_power_of_two(80, false), false),
        (etf_float(-0.0), false),
        (EtfTerm::Nil, false),
        (etf_list(vec![etf_atom("item")]), false),
        (
            EtfTerm::List {
                elements: vec![etf_atom("head")],
                tail: Box::new(etf_atom("tail")),
            },
            false,
        ),
        (
            EtfTerm::Map(vec![(etf_atom("key"), etf_atom("value"))]),
            false,
        ),
        (EtfTerm::Binary(vec![1, 2, 3]), false),
        (
            EtfTerm::BitBinary(
                EtfBitBinary::new(vec![0b1010_0000], 3).expect("valid three-bit is_tuple fixture"),
            ),
            false,
        ),
        (
            EtfTerm::Reference(
                ErlRef::new(identity_node, 4, &[5, 6, 7]).expect("valid fixture reference"),
            ),
            false,
        ),
    ]
}

fn is_tuple_guard_cases() -> Vec<(EtfTerm, bool)> {
    vec![
        (EtfTerm::Tuple(vec![]), true),
        (
            EtfTerm::Tuple(vec![
                etf_atom("outer"),
                EtfTerm::Tuple(vec![etf_atom("inner")]),
            ]),
            true,
        ),
        (etf_atom("ok"), false),
        (etf_list(vec![etf_atom("item")]), false),
        (
            EtfTerm::Map(vec![(etf_atom("key"), etf_atom("value"))]),
            false,
        ),
    ]
}

const LIST_TO_ATOM_ASCII_NAME: &str = "selected_atom_ascii_47";
const LIST_TO_ATOM_REPEAT_NAME: &str = "selected_dynamic_atom_6d22b7";

fn etf_dynamic_atom(name: &str) -> EtfTerm {
    EtfTerm::Atom(Atom::from_utf8(name.as_bytes()).expect("valid dynamic fixture atom"))
}

fn etf_charlist(codepoints: &[i32]) -> EtfTerm {
    etf_list(codepoints.iter().copied().map(etf_integer).collect())
}

fn etf_ascii_charlist(name: &str) -> EtfTerm {
    etf_charlist(&name.bytes().map(i32::from).collect::<Vec<_>>())
}

fn list_to_atom_max_multibyte_chars() -> EtfTerm {
    etf_charlist(&vec![0x1f642; 255])
}

fn list_to_atom_overlong_chars() -> EtfTerm {
    etf_charlist(&vec![0x1f642; 256])
}

fn list_to_atom_malformed_256th() -> EtfTerm {
    let mut elements = vec![etf_integer(i32::from(b'a')); 255];
    elements.push(etf_atom("malformed_256th"));
    etf_list(elements)
}

fn list_to_atom_improper_chars() -> EtfTerm {
    EtfTerm::List {
        elements: vec![etf_integer(i32::from(b'a'))],
        tail: Box::new(etf_atom("improper_tail")),
    }
}

fn list_to_atom_improper_after_max_chars() -> EtfTerm {
    EtfTerm::List {
        elements: vec![etf_integer(i32::from(b'a')); 255],
        tail: Box::new(etf_atom("improper_tail")),
    }
}

fn list_to_atom_nonlist() -> EtfTerm {
    EtfTerm::Tuple(vec![etf_atom("not_a_charlist"), etf_integer(42)])
}

fn expected_list_to_atom_error(reason: &str, argument: EtfTerm) -> EtfTerm {
    EtfTerm::Tuple(vec![
        etf_atom("error"),
        etf_atom(reason),
        EtfTerm::Tuple(vec![
            etf_atom("erlang"),
            etf_atom("list_to_atom"),
            argument,
            etf_atom("erl_erts_errors"),
        ]),
    ])
}

fn expected_list_to_atom_rows() -> EtfTerm {
    let unicode_name = "λ🙂";
    let max_name = "🙂".repeat(255);
    let repeated = etf_dynamic_atom(LIST_TO_ATOM_REPEAT_NAME);
    etf_list(vec![
        etf_ok(etf_dynamic_atom("")),
        etf_ok(etf_dynamic_atom(LIST_TO_ATOM_ASCII_NAME)),
        etf_ok(etf_dynamic_atom("\0")),
        etf_ok(etf_dynamic_atom(unicode_name)),
        etf_ok(etf_dynamic_atom(&max_name)),
        expected_list_to_atom_error("system_limit", list_to_atom_overlong_chars()),
        expected_list_to_atom_error("system_limit", list_to_atom_malformed_256th()),
        expected_list_to_atom_error("badarg", list_to_atom_improper_after_max_chars()),
        expected_list_to_atom_error("badarg", etf_charlist(&[0x11_0000])),
        expected_list_to_atom_error("badarg", etf_charlist(&[-1])),
        expected_list_to_atom_error("badarg", etf_charlist(&[0xd800])),
        expected_list_to_atom_error("badarg", etf_list(vec![etf_power_of_two(80, false)])),
        expected_list_to_atom_error("badarg", list_to_atom_improper_chars()),
        expected_list_to_atom_error("badarg", list_to_atom_nonlist()),
        EtfTerm::Tuple(vec![repeated.clone(), repeated]),
    ])
}

fn list_to_atom_invocations() -> Vec<(&'static str, EtfTerm)> {
    vec![
        ("list_to_atom_gc_bif", EtfTerm::Nil),
        (
            "list_to_atom_result",
            etf_ascii_charlist(LIST_TO_ATOM_ASCII_NAME),
        ),
        ("list_to_atom_gc_bif", etf_charlist(&[0])),
        ("list_to_atom_gc_bif", etf_charlist(&[0x03bb, 0x1f642])),
        ("list_to_atom_gc_bif", list_to_atom_max_multibyte_chars()),
        ("list_to_atom_gc_bif", list_to_atom_overlong_chars()),
        ("list_to_atom_gc_bif", list_to_atom_malformed_256th()),
        (
            "list_to_atom_result",
            list_to_atom_improper_after_max_chars(),
        ),
        ("list_to_atom_gc_bif", etf_charlist(&[0x11_0000])),
        ("list_to_atom_gc_bif", etf_charlist(&[-1])),
        ("list_to_atom_gc_bif", etf_charlist(&[0xd800])),
        (
            "list_to_atom_gc_bif",
            etf_list(vec![etf_power_of_two(80, false)]),
        ),
        ("list_to_atom_result", list_to_atom_improper_chars()),
        ("list_to_atom_gc_bif", list_to_atom_nonlist()),
        (
            "list_to_atom_repeat",
            etf_ascii_charlist(LIST_TO_ATOM_REPEAT_NAME),
        ),
    ]
}

fn is_list_expression_cases() -> Vec<(EtfTerm, bool)> {
    vec![
        (EtfTerm::Nil, true),
        (etf_list(vec![etf_atom("one"), etf_atom("two")]), true),
        (
            EtfTerm::List {
                elements: vec![etf_atom("head")],
                tail: Box::new(etf_atom("scalar_tail")),
            },
            true,
        ),
        (
            EtfTerm::List {
                elements: vec![EtfTerm::Tuple(vec![
                    etf_atom("compound_head"),
                    etf_power_of_two(80, false),
                ])],
                tail: Box::new(EtfTerm::Tuple(vec![
                    etf_atom("compound_tail"),
                    etf_list(vec![etf_integer(1), etf_integer(2)]),
                ])),
            },
            true,
        ),
        (etf_atom("ok"), false),
        (etf_power_of_two(80, false), false),
        (etf_float(1.5), false),
        (
            EtfTerm::Tuple(vec![etf_atom("tuple"), etf_integer(42)]),
            false,
        ),
        (
            EtfTerm::Map(vec![(etf_atom("key"), etf_atom("value"))]),
            false,
        ),
        (EtfTerm::Binary(vec![1, 2, 3]), false),
        (
            EtfTerm::BitBinary(
                EtfBitBinary::new(vec![0b1010_0000], 3).expect("valid three-bit is_list fixture"),
            ),
            false,
        ),
    ]
}

fn is_list_guard_cases() -> Vec<(EtfTerm, bool)> {
    vec![
        (EtfTerm::Nil, true),
        (etf_list(vec![etf_atom("item")]), true),
        (
            EtfTerm::List {
                elements: vec![etf_atom("head")],
                tail: Box::new(etf_atom("tail")),
            },
            true,
        ),
        (
            EtfTerm::List {
                elements: vec![EtfTerm::Tuple(vec![etf_atom("nested")])],
                tail: Box::new(EtfTerm::Map(vec![(etf_atom("tail"), etf_integer(42))])),
            },
            true,
        ),
        (EtfTerm::Tuple(vec![etf_atom("not_list")]), false),
        (
            EtfTerm::BitBinary(
                EtfBitBinary::new(vec![0b1010_0000], 3)
                    .expect("valid three-bit is_list guard fixture"),
            ),
            false,
        ),
    ]
}

fn expected_is_list_rows() -> EtfTerm {
    let mut rows = is_list_expression_cases()
        .into_iter()
        .map(|(_, is_list)| etf_atom(if is_list { "true" } else { "false" }))
        .collect::<Vec<_>>();
    rows.extend(
        is_list_guard_cases()
            .into_iter()
            .map(|(_, is_list)| etf_atom(if is_list { "list" } else { "not_list" })),
    );
    etf_list(rows)
}

fn expected_is_integer_rows() -> EtfTerm {
    let mut rows = is_integer_expression_cases()
        .into_iter()
        .map(|(_, is_integer)| etf_atom(if is_integer { "true" } else { "false" }))
        .collect::<Vec<_>>();
    rows.extend([
        etf_atom("integer"),
        etf_atom("integer"),
        etf_atom("not_integer"),
        etf_atom("not_integer"),
        etf_atom("not_integer"),
    ]);
    etf_list(rows)
}

fn expected_is_number_rows() -> EtfTerm {
    let mut rows = is_number_expression_cases()
        .into_iter()
        .map(|(_, is_number)| etf_atom(if is_number { "true" } else { "false" }))
        .collect::<Vec<_>>();
    rows.extend(
        is_number_guard_cases()
            .into_iter()
            .map(|(_, is_number)| etf_atom(if is_number { "number" } else { "not_number" })),
    );
    etf_list(rows)
}

fn expected_is_tuple_rows() -> EtfTerm {
    let mut rows = is_tuple_expression_cases()
        .into_iter()
        .map(|(_, is_tuple)| etf_atom(if is_tuple { "true" } else { "false" }))
        .collect::<Vec<_>>();
    rows.push(etf_atom("false"));
    rows.extend([etf_atom("false"), etf_atom("false")]);
    rows.extend(
        is_tuple_guard_cases()
            .into_iter()
            .map(|(_, is_tuple)| etf_atom(if is_tuple { "tuple" } else { "not_tuple" })),
    );
    etf_list(rows)
}

fn is_binary_partial(bit_len: u64) -> EtfTerm {
    let bits_in_last = u8::try_from(bit_len % 8).expect("partial bit count fits one byte");
    assert_ne!(bits_in_last, 0, "partial fixture must not be byte-aligned");
    let mut bytes = vec![u8::MAX; bit_len.div_ceil(8) as usize];
    *bytes
        .last_mut()
        .expect("positive partial width has one byte") = u8::MAX << (8 - bits_in_last);
    EtfTerm::BitBinary(
        EtfBitBinary::new(bytes, bits_in_last).expect("partial is_binary fixture has valid bits"),
    )
}

fn expected_bit_size_badarg(argument: EtfTerm) -> EtfTerm {
    EtfTerm::Tuple(vec![
        etf_atom("error"),
        etf_atom("badarg"),
        EtfTerm::Tuple(vec![
            etf_atom("erlang"),
            etf_atom("bit_size"),
            argument,
            etf_atom("erl_erts_errors"),
        ]),
    ])
}

fn expected_bit_size_rows() -> EtfTerm {
    etf_list(vec![
        etf_ok(etf_integer(0)),
        etf_ok(etf_integer(24)),
        etf_integer(0),
        etf_integer(24),
        etf_integer(3),
        etf_integer(9),
        etf_ok(etf_integer(3)),
        etf_ok(etf_integer(9)),
        expected_bit_size_badarg(compound_non_integer()),
        etf_atom("nine_bits"),
        etf_atom("not_bitstring"),
    ])
}

fn binary_part_subject() -> EtfTerm {
    EtfTerm::Binary(vec![0, 1, 2, 3, 4, 5])
}

fn binary_part_compound_nonbinary() -> EtfTerm {
    EtfTerm::Tuple(vec![
        etf_atom("not_a_binary"),
        EtfTerm::Tuple(vec![etf_atom("nested"), etf_integer(42)]),
    ])
}

fn expected_binary_part_badarg(
    module: &str,
    arguments: Vec<EtfTerm>,
    error_module: &str,
) -> EtfTerm {
    let function = if module == "erlang" {
        "binary_part"
    } else {
        "part"
    };
    EtfTerm::Tuple(vec![
        etf_atom("error"),
        etf_atom("badarg"),
        EtfTerm::Tuple(vec![
            etf_atom(module),
            etf_atom(function),
            etf_list(arguments),
            etf_atom(error_module),
        ]),
    ])
}

fn expected_binary_part_rows() -> EtfTerm {
    let subject = binary_part_subject();
    let compound = binary_part_compound_nonbinary();
    let p59 = etf_power_of_two(59, false);
    let p80 = etf_power_of_two(80, false);
    let u64_max = etf_power_of_two_minus_one(64);
    let n80 = etf_power_of_two(80, true);
    let i64_min = etf_power_of_two(63, true);
    let partial = is_binary_partial(3);
    let erlang_badarg =
        |arguments| expected_binary_part_badarg("erlang", arguments, "erl_erts_errors");
    let binary_badarg =
        |arguments| expected_binary_part_badarg("binary", arguments, "erl_stdlib_errors");
    etf_list(vec![
        etf_ok(EtfTerm::Binary(vec![1, 2, 3])),
        etf_ok(EtfTerm::Binary(vec![])),
        etf_ok(EtfTerm::Binary(vec![2, 3])),
        etf_ok(EtfTerm::Binary(vec![1, 2, 3])),
        etf_ok(EtfTerm::Binary(vec![2, 3])),
        etf_ok(EtfTerm::Binary(vec![1, 2, 3])),
        etf_ok(EtfTerm::Binary(vec![])),
        etf_ok(EtfTerm::Binary(vec![2, 3])),
        erlang_badarg(vec![compound.clone(), etf_integer(0), etf_integer(1)]),
        erlang_badarg(vec![subject.clone(), etf_integer(-1), etf_integer(1)]),
        erlang_badarg(vec![subject.clone(), p80.clone(), etf_integer(0)]),
        erlang_badarg(vec![subject.clone(), u64_max.clone(), etf_integer(1)]),
        erlang_badarg(vec![subject.clone(), etf_integer(0), n80]),
        erlang_badarg(vec![subject.clone(), etf_integer(0), i64_min.clone()]),
        erlang_badarg(vec![partial, etf_integer(0), etf_integer(0)]),
        erlang_badarg(vec![subject.clone(), etf_atom("not_a_range")]),
        erlang_badarg(vec![
            subject.clone(),
            EtfTerm::Tuple(vec![etf_integer(1), etf_integer(2), etf_integer(3)]),
        ]),
        erlang_badarg(vec![
            subject.clone(),
            EtfTerm::Tuple(vec![p59.clone(), etf_integer(0)]),
        ]),
        binary_badarg(vec![compound, etf_integer(0), etf_integer(1)]),
        binary_badarg(vec![subject.clone(), p80, etf_integer(0)]),
        binary_badarg(vec![subject.clone(), u64_max, etf_integer(1)]),
        binary_badarg(vec![subject.clone(), etf_integer(0), i64_min]),
        binary_badarg(vec![subject.clone(), etf_atom("not_a_range")]),
        binary_badarg(vec![
            subject.clone(),
            EtfTerm::Tuple(vec![etf_integer(1), etf_integer(2), etf_integer(3)]),
        ]),
        binary_badarg(vec![subject, EtfTerm::Tuple(vec![p59, etf_integer(0)])]),
        etf_atom("selected"),
        etf_atom("not_part"),
        etf_atom("selected"),
        etf_atom("not_part"),
    ])
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn binary_part_case_inputs() -> Vec<(&'static str, Vec<EtfTerm>)> {
    let subject = binary_part_subject();
    let compound = binary_part_compound_nonbinary();
    let p59 = etf_power_of_two(59, false);
    let p80 = etf_power_of_two(80, false);
    let u64_max = etf_power_of_two_minus_one(64);
    let n80 = etf_power_of_two(80, true);
    let i64_min = etf_power_of_two(63, true);
    vec![
        (
            "erlang_binary_part_3_result",
            vec![subject.clone(), etf_integer(1), etf_integer(3)],
        ),
        (
            "erlang_binary_part_3_result",
            vec![subject.clone(), etf_integer(6), etf_integer(0)],
        ),
        (
            "erlang_binary_part_3_result",
            vec![subject.clone(), etf_integer(4), etf_integer(-2)],
        ),
        (
            "erlang_binary_part_2_result",
            vec![
                subject.clone(),
                EtfTerm::Tuple(vec![etf_integer(1), etf_integer(3)]),
            ],
        ),
        (
            "erlang_binary_part_2_result",
            vec![
                subject.clone(),
                EtfTerm::Tuple(vec![etf_integer(4), etf_integer(-2)]),
            ],
        ),
        (
            "binary_part_3_result",
            vec![subject.clone(), etf_integer(1), etf_integer(3)],
        ),
        (
            "binary_part_3_result",
            vec![subject.clone(), etf_integer(6), etf_integer(0)],
        ),
        (
            "binary_part_2_result",
            vec![
                subject.clone(),
                EtfTerm::Tuple(vec![etf_integer(4), etf_integer(-2)]),
            ],
        ),
        (
            "erlang_binary_part_3_result",
            vec![compound.clone(), etf_integer(0), etf_integer(1)],
        ),
        (
            "erlang_binary_part_3_result",
            vec![subject.clone(), etf_integer(-1), etf_integer(1)],
        ),
        (
            "erlang_binary_part_3_result",
            vec![subject.clone(), p80.clone(), etf_integer(0)],
        ),
        (
            "erlang_binary_part_3_result",
            vec![subject.clone(), u64_max.clone(), etf_integer(1)],
        ),
        (
            "erlang_binary_part_3_result",
            vec![subject.clone(), etf_integer(0), n80],
        ),
        (
            "erlang_binary_part_3_result",
            vec![subject.clone(), etf_integer(0), i64_min.clone()],
        ),
        (
            "erlang_binary_part_3_result",
            vec![is_binary_partial(3), etf_integer(0), etf_integer(0)],
        ),
        (
            "erlang_binary_part_2_result",
            vec![subject.clone(), etf_atom("not_a_range")],
        ),
        (
            "erlang_binary_part_2_result",
            vec![
                subject.clone(),
                EtfTerm::Tuple(vec![etf_integer(1), etf_integer(2), etf_integer(3)]),
            ],
        ),
        (
            "erlang_binary_part_2_result",
            vec![
                subject.clone(),
                EtfTerm::Tuple(vec![p59.clone(), etf_integer(0)]),
            ],
        ),
        (
            "binary_part_3_result",
            vec![compound, etf_integer(0), etf_integer(1)],
        ),
        (
            "binary_part_3_result",
            vec![subject.clone(), p80, etf_integer(0)],
        ),
        (
            "binary_part_3_result",
            vec![subject.clone(), u64_max, etf_integer(1)],
        ),
        (
            "binary_part_3_result",
            vec![subject.clone(), etf_integer(0), i64_min],
        ),
        (
            "binary_part_2_result",
            vec![subject.clone(), etf_atom("not_a_range")],
        ),
        (
            "binary_part_2_result",
            vec![
                subject.clone(),
                EtfTerm::Tuple(vec![etf_integer(1), etf_integer(2), etf_integer(3)]),
            ],
        ),
        (
            "binary_part_2_result",
            vec![subject.clone(), EtfTerm::Tuple(vec![p59, etf_integer(0)])],
        ),
        (
            "erlang_binary_part_3_guard",
            vec![
                subject.clone(),
                etf_integer(1),
                etf_integer(2),
                EtfTerm::Binary(vec![1, 2]),
            ],
        ),
        (
            "erlang_binary_part_3_guard",
            vec![
                subject.clone(),
                etf_power_of_two(80, false),
                etf_integer(0),
                EtfTerm::Binary(vec![]),
            ],
        ),
        (
            "erlang_binary_part_2_guard",
            vec![
                subject.clone(),
                EtfTerm::Tuple(vec![etf_integer(4), etf_integer(-2)]),
                EtfTerm::Binary(vec![2, 3]),
            ],
        ),
        (
            "erlang_binary_part_2_guard",
            vec![subject, etf_atom("not_a_range"), EtfTerm::Binary(vec![])],
        ),
    ]
}

fn expected_binary_part_unaligned_thresholds() -> EtfTerm {
    EtfTerm::Tuple(vec![
        EtfTerm::Binary(vec![u8::MAX; 64]),
        EtfTerm::Binary(vec![u8::MAX; 64]),
        EtfTerm::Binary(vec![u8::MAX; 65]),
        EtfTerm::Binary(vec![u8::MAX; 65]),
    ])
}

fn expected_is_binary_rows() -> EtfTerm {
    etf_list(vec![
        etf_atom("true"),
        etf_atom("true"),
        etf_atom("true"),
        etf_atom("true"),
        EtfTerm::Tuple(vec![etf_atom("false"), etf_atom("bitstring")]),
        EtfTerm::Tuple(vec![etf_atom("false"), etf_atom("bitstring")]),
        etf_atom("false"),
        etf_atom("binary"),
        etf_atom("not_binary"),
        etf_atom("not_binary"),
    ])
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn expected_is_function_invalid_guard_rows() -> EtfTerm {
    etf_list(vec![
        etf_ok(etf_atom("not_callable")),
        etf_ok(etf_atom("not_callable")),
    ])
}

fn expected_is_function_badarg(value: EtfTerm, arity: EtfTerm) -> EtfTerm {
    EtfTerm::Tuple(vec![
        etf_atom("error"),
        etf_atom("badarg"),
        EtfTerm::Tuple(vec![
            etf_atom("erlang"),
            etf_atom("is_function"),
            value,
            arity,
            etf_atom("erl_erts_errors"),
        ]),
    ])
}

fn expected_is_function_arity_rows() -> EtfTerm {
    let compound = compound_non_integer();
    let negative_inline_but_otp_boxed = etf_negative_power_of_two_plus_low(59, 1);
    let negative_wide = etf_power_of_two(80, true);
    let invalid_atom = etf_atom("not_an_arity");
    etf_list(vec![
        etf_ok(etf_atom("true")),
        etf_ok(etf_atom("false")),
        etf_ok(etf_atom("true")),
        etf_ok(etf_atom("false")),
        etf_ok(etf_atom("false")),
        etf_ok(etf_atom("false")),
        etf_ok(etf_atom("false")),
        etf_ok(etf_atom("false")),
        expected_is_function_badarg(compound.clone(), etf_integer(-1)),
        expected_is_function_badarg(compound.clone(), negative_inline_but_otp_boxed),
        expected_is_function_badarg(compound.clone(), negative_wide),
        expected_is_function_badarg(compound.clone(), invalid_atom),
        etf_atom("callable"),
        etf_atom("not_callable"),
        etf_atom("callable"),
        etf_atom("not_callable"),
        etf_ok(etf_atom("not_callable")),
        etf_ok(etf_atom("not_callable")),
        etf_atom("callable"),
        etf_atom("not_callable"),
    ])
}

fn is_integer_guard_cases() -> Vec<EtfTerm> {
    vec![
        etf_power_of_two(80, false),
        etf_integer(-17),
        etf_float(1.5),
        EtfTerm::Tuple(vec![etf_atom("tuple"), etf_integer(42)]),
        EtfTerm::BitBinary(
            EtfBitBinary::new(vec![0b1010_0000], 3).expect("valid three-bit bitstring"),
        ),
    ]
}

fn is_integer_range_cases() -> Vec<(EtfTerm, EtfTerm, EtfTerm, bool)> {
    let p59 = etf_power_of_two(59, false);
    let n59 = etf_power_of_two(59, true);
    let p80 = etf_power_of_two(80, false);
    let n80 = etf_power_of_two(80, true);
    let max = etf_max_bignum(false);
    let negative_max = etf_max_bignum(true);
    vec![
        (etf_integer(0), etf_integer(0), etf_integer(0), true),
        (etf_integer(5), etf_integer(5), etf_integer(9), true),
        (etf_integer(9), etf_integer(5), etf_integer(9), true),
        (etf_integer(4), etf_integer(5), etf_integer(9), false),
        (etf_integer(10), etf_integer(5), etf_integer(9), false),
        (etf_integer(5), etf_integer(9), etf_integer(5), false),
        (etf_integer(-5), etf_integer(-10), etf_integer(-1), true),
        (etf_integer(-11), etf_integer(-10), etf_integer(-1), false),
        (p59.clone(), p59, p80.clone(), true),
        (n59.clone(), n80.clone(), n59, true),
        (p80.clone(), n80.clone(), p80.clone(), true),
        (n80.clone(), n80.clone(), p80.clone(), true),
        (etf_integer(0), n80.clone(), p80.clone(), true),
        (
            etf_power_of_two(100, false),
            n80.clone(),
            p80.clone(),
            false,
        ),
        (etf_float(5.0), n80.clone(), p80.clone(), false),
        (compound_non_integer(), n80, p80, false),
        (max.clone(), negative_max.clone(), max.clone(), true),
        (
            negative_max.clone(),
            negative_max.clone(),
            max.clone(),
            true,
        ),
        (max.clone(), max.clone(), max, true),
        (
            negative_max.clone(),
            negative_max.clone(),
            negative_max,
            true,
        ),
    ]
}

fn is_integer_range_badarg_cases() -> Vec<(EtfTerm, EtfTerm, EtfTerm)> {
    let compound = compound_non_integer();
    vec![
        (etf_integer(5), etf_atom("bad_lower"), etf_integer(10)),
        (etf_integer(5), etf_integer(0), etf_float(10.0)),
        (
            compound.clone(),
            etf_atom("bad_lower"),
            etf_power_of_two(80, false),
        ),
        (
            compound,
            etf_power_of_two(80, true),
            etf_list(vec![etf_atom("bad_upper")]),
        ),
    ]
}

fn is_integer_range_guard_cases() -> Vec<(EtfTerm, EtfTerm, EtfTerm, bool)> {
    let compound = compound_non_integer();
    vec![
        (etf_integer(5), etf_integer(0), etf_integer(10), true),
        (
            etf_power_of_two(59, false),
            etf_power_of_two(59, false),
            etf_power_of_two(80, false),
            true,
        ),
        (
            etf_power_of_two(80, true),
            etf_power_of_two(80, true),
            etf_power_of_two(59, true),
            true,
        ),
        (etf_integer(11), etf_integer(0), etf_integer(10), false),
        (
            compound.clone(),
            etf_power_of_two(80, true),
            etf_power_of_two(80, false),
            false,
        ),
        (etf_integer(5), etf_integer(10), etf_integer(0), false),
        (
            compound.clone(),
            etf_atom("bad_lower"),
            etf_power_of_two(80, false),
            false,
        ),
        (
            compound,
            etf_power_of_two(80, true),
            etf_atom("bad_upper"),
            false,
        ),
    ]
}

fn expected_is_integer_range_badarg(value: EtfTerm, lower: EtfTerm, upper: EtfTerm) -> EtfTerm {
    EtfTerm::Tuple(vec![
        etf_atom("error"),
        etf_atom("badarg"),
        EtfTerm::Tuple(vec![
            etf_atom("erlang"),
            etf_atom("is_integer"),
            value,
            lower,
            upper,
            etf_atom("erl_erts_errors"),
        ]),
    ])
}

fn expected_is_integer_range_rows() -> EtfTerm {
    let mut rows = is_integer_range_cases()
        .into_iter()
        .map(|(_, _, _, in_range)| etf_ok(etf_atom(if in_range { "true" } else { "false" })))
        .collect::<Vec<_>>();
    rows.extend(
        is_integer_range_badarg_cases()
            .into_iter()
            .map(|(value, lower, upper)| expected_is_integer_range_badarg(value, lower, upper)),
    );
    rows.extend(
        is_integer_range_guard_cases()
            .into_iter()
            .map(|(_, _, _, in_range)| {
                etf_atom(if in_range { "in_range" } else { "out_of_range" })
            }),
    );
    etf_list(rows)
}

fn max_length_atom() -> EtfTerm {
    etf_atom(&"a".repeat(255))
}

fn is_atom_expression_cases() -> Vec<(EtfTerm, bool)> {
    let identity_node = Atom::known("identity@fixture");
    vec![
        (etf_atom("ok"), true),
        (etf_atom("true"), true),
        (etf_atom("false"), true),
        (etf_atom("undefined"), true),
        (etf_atom("TRUE"), true),
        (etf_atom(""), true),
        (etf_atom("\u{03bb}"), true),
        (max_length_atom(), true),
        (EtfTerm::Nil, false),
        (etf_integer(0), false),
        (etf_power_of_two(59, false), false),
        (etf_power_of_two(80, false), false),
        (etf_float(1.5), false),
        (etf_list(vec![etf_atom("item")]), false),
        (
            EtfTerm::List {
                elements: vec![etf_atom("head")],
                tail: Box::new(etf_atom("tail")),
            },
            false,
        ),
        (
            EtfTerm::Tuple(vec![etf_atom("tuple"), etf_integer(42)]),
            false,
        ),
        (
            EtfTerm::Map(vec![(etf_atom("key"), etf_atom("value"))]),
            false,
        ),
        (EtfTerm::Binary(vec![1, 2, 3]), false),
        (
            EtfTerm::BitBinary(
                EtfBitBinary::new(vec![0b1010_0000], 3).expect("valid three-bit bitstring"),
            ),
            false,
        ),
        (
            EtfTerm::Pid(ErlPid::new(identity_node.clone(), 1, 2, 3)),
            false,
        ),
        (
            EtfTerm::Reference(
                ErlRef::new(identity_node, 4, &[5, 6, 7]).expect("valid fixture reference"),
            ),
            false,
        ),
    ]
}

fn is_atom_guard_cases() -> Vec<(EtfTerm, bool)> {
    vec![
        (etf_atom("ok"), true),
        (etf_atom(""), true),
        (etf_atom("\u{03bb}"), true),
        (max_length_atom(), true),
        (EtfTerm::Nil, false),
        (etf_power_of_two(59, false), false),
        (
            EtfTerm::Tuple(vec![etf_atom("tuple"), etf_integer(42)]),
            false,
        ),
    ]
}

fn expected_is_atom_rows() -> EtfTerm {
    let mut rows = is_atom_expression_cases()
        .into_iter()
        .map(|(_, is_atom)| etf_atom(if is_atom { "true" } else { "false" }))
        .collect::<Vec<_>>();
    rows.extend(
        is_atom_guard_cases()
            .into_iter()
            .map(|(_, is_atom)| etf_atom(if is_atom { "atom" } else { "not_atom" })),
    );
    etf_list(rows)
}

fn is_boolean_expression_cases() -> Vec<(EtfTerm, bool)> {
    let identity_node = Atom::known("identity@fixture");
    vec![
        (etf_atom("true"), true),
        (etf_atom("false"), true),
        (etf_atom("ok"), false),
        (etf_atom("undefined"), false),
        (etf_atom("TRUE"), false),
        (etf_atom(""), false),
        (etf_integer(0), false),
        (etf_power_of_two(59, false), false),
        (etf_power_of_two(80, false), false),
        (etf_float(1.5), false),
        (EtfTerm::Nil, false),
        (etf_list(vec![etf_atom("item")]), false),
        (
            EtfTerm::List {
                elements: vec![etf_atom("head")],
                tail: Box::new(etf_atom("tail")),
            },
            false,
        ),
        (
            EtfTerm::Tuple(vec![etf_atom("tuple"), etf_integer(42)]),
            false,
        ),
        (
            EtfTerm::Map(vec![(etf_atom("key"), etf_atom("value"))]),
            false,
        ),
        (EtfTerm::Binary(vec![1, 2, 3]), false),
        (
            EtfTerm::BitBinary(
                EtfBitBinary::new(vec![0b1010_0000], 3).expect("valid three-bit bitstring"),
            ),
            false,
        ),
        (
            EtfTerm::Pid(ErlPid::new(identity_node.clone(), 1, 2, 3)),
            false,
        ),
        (
            EtfTerm::Reference(
                ErlRef::new(identity_node, 4, &[5, 6, 7]).expect("valid fixture reference"),
            ),
            false,
        ),
    ]
}

fn is_boolean_guard_cases() -> Vec<(EtfTerm, bool)> {
    vec![
        (etf_atom("true"), true),
        (etf_atom("false"), true),
        (etf_atom("ok"), false),
        (etf_atom("TRUE"), false),
        (
            EtfTerm::Tuple(vec![etf_atom("tuple"), etf_integer(42)]),
            false,
        ),
        (
            EtfTerm::BitBinary(
                EtfBitBinary::new(vec![0b1010_0000], 3).expect("valid three-bit bitstring"),
            ),
            false,
        ),
    ]
}

fn expected_is_boolean_rows() -> EtfTerm {
    let mut rows = is_boolean_expression_cases()
        .into_iter()
        .map(|(_, is_boolean)| etf_atom(if is_boolean { "true" } else { "false" }))
        .collect::<Vec<_>>();
    rows.extend(
        is_boolean_guard_cases()
            .into_iter()
            .map(|(_, is_boolean)| etf_atom(if is_boolean { "boolean" } else { "not_boolean" })),
    );
    etf_list(rows)
}

fn expected_abs_badarg(argument: EtfTerm) -> EtfTerm {
    EtfTerm::Tuple(vec![
        etf_atom("error"),
        etf_atom("badarg"),
        EtfTerm::Tuple(vec![
            etf_atom("erlang"),
            etf_atom("abs"),
            argument,
            etf_atom("erl_erts_errors"),
        ]),
    ])
}

fn abs_expression_cases() -> Vec<(EtfTerm, EtfTerm)> {
    vec![
        (etf_integer(0), etf_integer(0)),
        (etf_integer(17), etf_integer(17)),
        (etf_integer(-17), etf_integer(17)),
        (etf_power_of_two(59, true), etf_power_of_two(59, false)),
        (etf_power_of_two(60, true), etf_power_of_two(60, false)),
        (etf_power_of_two(63, true), etf_power_of_two(63, false)),
        (etf_power_of_two(100, false), etf_power_of_two(100, false)),
        (etf_power_of_two(100, true), etf_power_of_two(100, false)),
        (etf_float(1.5), etf_float(1.5)),
        (etf_float(-1.5), etf_float(1.5)),
        (etf_float(0.0), etf_float(0.0)),
        (etf_float(-0.0), etf_float(0.0)),
    ]
}

fn expected_abs_rows() -> EtfTerm {
    let invalid = compound_non_integer();
    let mut rows = abs_expression_cases()
        .into_iter()
        .map(|(_, expected)| etf_ok(expected))
        .collect::<Vec<_>>();
    rows.push(expected_abs_badarg(invalid.clone()));
    rows.push(etf_power_of_two(100, false));
    rows.push(etf_atom("not_abs"));
    etf_list(rows)
}

fn expected_abs_max_rows() -> EtfTerm {
    let max = etf_max_bignum(false);
    etf_list(vec![etf_ok(max.clone()), etf_ok(max)])
}

fn etf_float_limb_rounding_integer(negative: bool) -> EtfTerm {
    let mut digits = vec![0; 15];
    digits[0] = 1;
    digits[7] = 1 << 7;
    digits[14] = 1 << 4;
    EtfTerm::BigInt(EtfBigInt {
        sign: if negative {
            EtfSign::Negative
        } else {
            EtfSign::Positive
        },
        digits,
    })
}

fn expected_float_badarg(argument: EtfTerm) -> EtfTerm {
    EtfTerm::Tuple(vec![
        etf_atom("error"),
        etf_atom("badarg"),
        EtfTerm::Tuple(vec![
            etf_atom("erlang"),
            etf_atom("float"),
            argument,
            etf_atom("erl_erts_errors"),
        ]),
    ])
}

fn float_expression_cases() -> Vec<(EtfTerm, EtfTerm)> {
    let two_pow_53 = 9_007_199_254_740_992.0_f64;
    let two_pow_59 = 576_460_752_303_423_488.0_f64;
    let two_pow_1023 = f64::from_bits(0x7fe0_0000_0000_0000);
    vec![
        (etf_float(0.0), etf_float(0.0)),
        (etf_float(-0.0), etf_float(-0.0)),
        (etf_float(1.5), etf_float(1.5)),
        (etf_float(-1.5), etf_float(-1.5)),
        (etf_float(f64::MAX), etf_float(f64::MAX)),
        (etf_float(-f64::MAX), etf_float(-f64::MAX)),
        (etf_integer(0), etf_float(0.0)),
        (etf_integer(17), etf_float(17.0)),
        (etf_integer(-17), etf_float(-17.0)),
        (etf_power_of_two(59, false), etf_float(two_pow_59)),
        (etf_power_of_two(59, true), etf_float(-two_pow_59)),
        (etf_power_of_two_minus_one(53), etf_float(two_pow_53 - 1.0)),
        (etf_power_of_two(53, false), etf_float(two_pow_53)),
        (etf_power_of_two_plus_low(53, 1), etf_float(two_pow_53)),
        (
            etf_negative_power_of_two_plus_low(53, 1),
            etf_float(-two_pow_53),
        ),
        (
            etf_float_limb_rounding_integer(false),
            etf_float(f64::from_bits(0x4730_0000_0000_0000)),
        ),
        (
            etf_float_limb_rounding_integer(true),
            etf_float(f64::from_bits(0xc730_0000_0000_0000)),
        ),
        (etf_power_of_two(1023, false), etf_float(two_pow_1023)),
        (etf_power_of_two(1023, true), etf_float(-two_pow_1023)),
        (
            etf_exact_large_integer_from_float(f64::MAX),
            etf_float(f64::MAX),
        ),
        (
            etf_exact_large_integer_from_float(-f64::MAX),
            etf_float(-f64::MAX),
        ),
    ]
}

fn expected_float_rows() -> EtfTerm {
    let compound = compound_non_integer();
    let overflow_positive = etf_power_of_two(1024, false);
    let overflow_negative = etf_power_of_two(1024, true);
    let limb_float = etf_float(f64::from_bits(0x4730_0000_0000_0000));
    let mut rows = float_expression_cases()
        .into_iter()
        .map(|(_, expected)| etf_ok(expected))
        .collect::<Vec<_>>();
    rows.push(expected_float_badarg(overflow_positive));
    rows.push(expected_float_badarg(overflow_negative));
    rows.push(expected_float_badarg(etf_atom("not_number")));
    rows.push(expected_float_badarg(compound));
    rows.push(limb_float);
    rows.push(etf_float(-0.0));
    rows.push(etf_atom("not_number"));
    rows.push(etf_atom("not_number"));
    etf_list(rows)
}

fn etf_exact_large_integer_from_float(value: f64) -> EtfTerm {
    assert!(value.is_finite());
    assert_eq!(value.fract(), 0.0);
    let bits = value.abs().to_bits();
    let raw_exponent = ((bits >> 52) & 0x7ff) as i32;
    let exponent = raw_exponent - 1023;
    assert!(
        exponent >= 52,
        "the helper is only for exact large integers"
    );
    let significand = (1_u64 << 52) | (bits & ((1_u64 << 52) - 1));
    let shift = usize::try_from(exponent - 52).expect("nonnegative binary shift");
    let mut digits = vec![0; shift / 8];
    let mut high = significand << (shift % 8);
    while high != 0 {
        digits.push(high as u8);
        high >>= 8;
    }
    EtfTerm::BigInt(EtfBigInt {
        sign: if value.is_sign_negative() {
            EtfSign::Negative
        } else {
            EtfSign::Positive
        },
        digits,
    })
}

fn expected_floor_badarg(argument: EtfTerm) -> EtfTerm {
    EtfTerm::Tuple(vec![
        etf_atom("error"),
        etf_atom("badarg"),
        EtfTerm::Tuple(vec![
            etf_atom("erlang"),
            etf_atom("floor"),
            argument,
            etf_atom("erl_erts_errors"),
        ]),
    ])
}

fn floor_expression_cases() -> Vec<(EtfTerm, EtfTerm)> {
    let two_pow_63 = 9_223_372_036_854_775_808.0_f64;
    vec![
        (etf_integer(0), etf_integer(0)),
        (etf_integer(17), etf_integer(17)),
        (etf_integer(-17), etf_integer(-17)),
        (etf_power_of_two(59, false), etf_power_of_two(59, false)),
        (etf_power_of_two(59, true), etf_power_of_two(59, true)),
        (etf_power_of_two(100, false), etf_power_of_two(100, false)),
        (etf_power_of_two(100, true), etf_power_of_two(100, true)),
        (etf_float(0.0), etf_integer(0)),
        (etf_float(-0.0), etf_integer(0)),
        (etf_float(0.5), etf_integer(0)),
        (etf_float(-0.5), etf_integer(-1)),
        (etf_float(1.5), etf_integer(1)),
        (etf_float(-1.5), etf_integer(-2)),
        (etf_float(-0.499_999_999_999_999_94), etf_integer(-1)),
        (etf_float(-0.500_000_000_000_000_1), etf_integer(-1)),
        (etf_float(-0.999_999_999_999_999_9), etf_integer(-1)),
        (etf_float(-1.000_000_000_000_000_2), etf_integer(-2)),
        (
            etf_float(two_pow_63),
            etf_exact_large_integer_from_float(two_pow_63),
        ),
        (
            etf_float(-two_pow_63),
            etf_exact_large_integer_from_float(-two_pow_63),
        ),
        (
            etf_float(1.0e30),
            etf_exact_large_integer_from_float(1.0e30),
        ),
        (
            etf_float(-1.0e30),
            etf_exact_large_integer_from_float(-1.0e30),
        ),
        (
            etf_float(f64::MAX),
            etf_exact_large_integer_from_float(f64::MAX),
        ),
        (
            etf_float(-f64::MAX),
            etf_exact_large_integer_from_float(-f64::MAX),
        ),
    ]
}

fn expected_floor_rows() -> EtfTerm {
    let invalid = compound_non_integer();
    let mut rows = floor_expression_cases()
        .into_iter()
        .map(|(_, expected)| etf_ok(expected))
        .collect::<Vec<_>>();
    rows.push(expected_floor_badarg(invalid));
    rows.push(etf_integer(-2));
    rows.push(etf_power_of_two(100, false));
    rows.push(etf_integer(-1));
    rows.push(etf_atom("not_number"));
    rows.push(etf_atom("not_number"));
    etf_list(rows)
}

fn expected_floor_max_rows() -> EtfTerm {
    etf_list(vec![
        etf_ok(etf_max_bignum(false)),
        etf_ok(etf_max_bignum(true)),
    ])
}

fn expected_trunc_badarg(argument: EtfTerm) -> EtfTerm {
    EtfTerm::Tuple(vec![
        etf_atom("error"),
        etf_atom("badarg"),
        EtfTerm::Tuple(vec![
            etf_atom("erlang"),
            etf_atom("trunc"),
            argument,
            etf_atom("erl_erts_errors"),
        ]),
    ])
}

fn trunc_expression_cases() -> Vec<(EtfTerm, EtfTerm)> {
    let two_pow_63 = 9_223_372_036_854_775_808.0_f64;
    vec![
        (etf_integer(0), etf_integer(0)),
        (etf_integer(17), etf_integer(17)),
        (etf_integer(-17), etf_integer(-17)),
        (etf_power_of_two(59, false), etf_power_of_two(59, false)),
        (etf_power_of_two(59, true), etf_power_of_two(59, true)),
        (etf_power_of_two(100, false), etf_power_of_two(100, false)),
        (etf_power_of_two(100, true), etf_power_of_two(100, true)),
        (etf_float(0.0), etf_integer(0)),
        (etf_float(-0.0), etf_integer(0)),
        (etf_float(0.5), etf_integer(0)),
        (etf_float(-0.5), etf_integer(0)),
        (etf_float(1.5), etf_integer(1)),
        (etf_float(-1.5), etf_integer(-1)),
        (etf_float(0.999_999_999_999_999_9), etf_integer(0)),
        (etf_float(1.000_000_000_000_000_2), etf_integer(1)),
        (etf_float(-0.999_999_999_999_999_9), etf_integer(0)),
        (etf_float(-1.000_000_000_000_000_2), etf_integer(-1)),
        (
            etf_float(two_pow_63),
            etf_exact_large_integer_from_float(two_pow_63),
        ),
        (
            etf_float(-two_pow_63),
            etf_exact_large_integer_from_float(-two_pow_63),
        ),
        (
            etf_float(1.0e30),
            etf_exact_large_integer_from_float(1.0e30),
        ),
        (
            etf_float(-1.0e30),
            etf_exact_large_integer_from_float(-1.0e30),
        ),
        (
            etf_float(f64::MAX),
            etf_exact_large_integer_from_float(f64::MAX),
        ),
        (
            etf_float(-f64::MAX),
            etf_exact_large_integer_from_float(-f64::MAX),
        ),
    ]
}

fn expected_trunc_rows() -> EtfTerm {
    let invalid = compound_non_integer();
    let mut rows = trunc_expression_cases()
        .into_iter()
        .map(|(_, expected)| etf_ok(expected))
        .collect::<Vec<_>>();
    rows.push(expected_trunc_badarg(invalid));
    rows.push(etf_integer(-1));
    rows.push(etf_power_of_two(100, false));
    rows.push(etf_integer(0));
    rows.push(etf_atom("not_number"));
    rows.push(etf_atom("not_number"));
    etf_list(rows)
}

fn expected_trunc_max_rows() -> EtfTerm {
    etf_list(vec![
        etf_ok(etf_max_bignum(false)),
        etf_ok(etf_max_bignum(true)),
    ])
}

fn expected_round_badarg(argument: EtfTerm) -> EtfTerm {
    EtfTerm::Tuple(vec![
        etf_atom("error"),
        etf_atom("badarg"),
        EtfTerm::Tuple(vec![
            etf_atom("erlang"),
            etf_atom("round"),
            argument,
            etf_atom("erl_erts_errors"),
        ]),
    ])
}

fn round_expression_cases() -> Vec<(EtfTerm, EtfTerm)> {
    let two_pow_63 = 9_223_372_036_854_775_808.0_f64;
    vec![
        (etf_integer(0), etf_integer(0)),
        (etf_integer(17), etf_integer(17)),
        (etf_integer(-17), etf_integer(-17)),
        (etf_power_of_two(59, false), etf_power_of_two(59, false)),
        (etf_power_of_two(59, true), etf_power_of_two(59, true)),
        (etf_power_of_two(100, false), etf_power_of_two(100, false)),
        (etf_power_of_two(100, true), etf_power_of_two(100, true)),
        (etf_float(-0.0), etf_integer(0)),
        (etf_float(0.5), etf_integer(1)),
        (etf_float(-0.5), etf_integer(-1)),
        (etf_float(1.5), etf_integer(2)),
        (etf_float(-1.5), etf_integer(-2)),
        (etf_float(0.499_999_999_999_999_94), etf_integer(0)),
        (etf_float(0.500_000_000_000_000_1), etf_integer(1)),
        (etf_float(-0.499_999_999_999_999_94), etf_integer(0)),
        (etf_float(-0.500_000_000_000_000_1), etf_integer(-1)),
        (
            etf_float(two_pow_63),
            etf_exact_large_integer_from_float(two_pow_63),
        ),
        (
            etf_float(-two_pow_63),
            etf_exact_large_integer_from_float(-two_pow_63),
        ),
        (
            etf_float(1.0e30),
            etf_exact_large_integer_from_float(1.0e30),
        ),
        (
            etf_float(f64::MAX),
            etf_exact_large_integer_from_float(f64::MAX),
        ),
    ]
}

fn expected_round_rows() -> EtfTerm {
    let invalid = compound_non_integer();
    let mut rows = round_expression_cases()
        .into_iter()
        .map(|(_, expected)| etf_ok(expected))
        .collect::<Vec<_>>();
    rows.push(expected_round_badarg(invalid));
    rows.push(etf_integer(-2));
    rows.push(etf_power_of_two(100, false));
    rows.push(etf_atom("not_number"));
    etf_list(rows)
}

fn expected_round_max_rows() -> EtfTerm {
    etf_list(vec![
        etf_ok(etf_max_bignum(false)),
        etf_ok(etf_max_bignum(true)),
    ])
}

fn expected_neg_badarith(argument: EtfTerm) -> EtfTerm {
    EtfTerm::Tuple(vec![
        etf_atom("error"),
        etf_atom("badarith"),
        EtfTerm::Tuple(vec![
            etf_atom("erlang"),
            etf_atom("-"),
            argument,
            etf_atom("erl_erts_errors"),
        ]),
    ])
}

fn neg_expression_cases() -> Vec<(EtfTerm, EtfTerm)> {
    vec![
        (etf_integer(0), etf_integer(0)),
        (etf_integer(17), etf_integer(-17)),
        (etf_integer(-17), etf_integer(17)),
        (etf_power_of_two(59, false), etf_power_of_two(59, true)),
        (etf_power_of_two(59, true), etf_power_of_two(59, false)),
        (etf_power_of_two(60, false), etf_power_of_two(60, true)),
        (etf_power_of_two(60, true), etf_power_of_two(60, false)),
        (etf_power_of_two(63, false), etf_power_of_two(63, true)),
        (etf_power_of_two(63, true), etf_power_of_two(63, false)),
        (etf_power_of_two(100, false), etf_power_of_two(100, true)),
        (etf_power_of_two(100, true), etf_power_of_two(100, false)),
        (etf_float(1.5), etf_float(-1.5)),
        (etf_float(-1.5), etf_float(1.5)),
        (etf_float(0.0), etf_float(-0.0)),
        (etf_float(-0.0), etf_float(0.0)),
    ]
}

fn expected_neg_rows() -> EtfTerm {
    let invalid = compound_non_integer();
    let mut rows = neg_expression_cases()
        .into_iter()
        .map(|(_, expected)| etf_ok(expected))
        .collect::<Vec<_>>();
    rows.push(expected_neg_badarith(invalid));
    rows.push(etf_power_of_two(100, false));
    rows.push(etf_atom("not_neg"));
    etf_list(rows)
}

fn expected_neg_max_rows() -> EtfTerm {
    etf_list(vec![
        etf_ok(etf_max_bignum(true)),
        etf_ok(etf_max_bignum(false)),
    ])
}

fn expected_bnot_badarith(argument: EtfTerm) -> EtfTerm {
    EtfTerm::Tuple(vec![
        etf_atom("error"),
        etf_atom("badarith"),
        EtfTerm::Tuple(vec![
            etf_atom("erlang"),
            etf_atom("bnot"),
            argument,
            etf_atom("erl_erts_errors"),
        ]),
    ])
}

fn bnot_expression_cases() -> Vec<(EtfTerm, EtfTerm)> {
    vec![
        (etf_integer(0), etf_integer(-1)),
        (etf_integer(-1), etf_integer(0)),
        (etf_integer(17), etf_integer(-18)),
        (etf_integer(-17), etf_integer(16)),
        (etf_power_of_two_minus_one(59), etf_power_of_two(59, true)),
        (etf_power_of_two(59, true), etf_power_of_two_minus_one(59)),
        (
            etf_power_of_two(60, false),
            etf_negative_power_of_two_plus_low(60, 1),
        ),
        (etf_power_of_two(60, true), etf_power_of_two_minus_one(60)),
        (
            etf_power_of_two(63, false),
            etf_negative_power_of_two_plus_low(63, 1),
        ),
        (etf_power_of_two(63, true), etf_power_of_two_minus_one(63)),
        (
            etf_power_of_two(100, false),
            etf_negative_power_of_two_plus_low(100, 1),
        ),
        (etf_power_of_two(100, true), etf_power_of_two_minus_one(100)),
    ]
}

fn expected_bnot_rows() -> EtfTerm {
    let invalid = compound_non_integer();
    let float = etf_float(1.0);
    let mut rows = bnot_expression_cases()
        .into_iter()
        .map(|(_, expected)| etf_ok(expected))
        .collect::<Vec<_>>();
    rows.push(expected_bnot_badarith(invalid.clone()));
    rows.push(expected_bnot_badarith(float));
    rows.push(etf_power_of_two_minus_one(100));
    rows.push(etf_atom("not_bnot"));
    etf_list(rows)
}

fn expected_bnot_max_rows() -> EtfTerm {
    etf_list(vec![
        EtfTerm::Tuple(vec![
            etf_atom("error"),
            etf_atom("system_limit"),
            EtfTerm::Tuple(vec![
                etf_atom("erlang"),
                etf_atom("bnot"),
                etf_atom("arg_preserved"),
                etf_atom("erl_erts_errors"),
            ]),
        ]),
        etf_ok(etf_max_bignum_minus_one()),
        etf_atom("not_bnot"),
    ])
}

fn expected_band_badarith(left: EtfTerm, right: EtfTerm) -> EtfTerm {
    EtfTerm::Tuple(vec![
        etf_atom("error"),
        etf_atom("badarith"),
        EtfTerm::Tuple(vec![
            etf_atom("erlang"),
            etf_atom("band"),
            left,
            right,
            etf_atom("erl_erts_errors"),
        ]),
    ])
}

fn band_expression_cases() -> Vec<(EtfTerm, EtfTerm, EtfTerm)> {
    vec![
        (etf_integer(12), etf_integer(10), etf_integer(8)),
        (etf_integer(-7), etf_integer(-3), etf_integer(-7)),
        (
            etf_power_of_two(59, false),
            etf_integer(-1),
            etf_power_of_two(59, false),
        ),
        (
            etf_power_of_two(100, true),
            etf_power_of_two_plus_low(100, 255),
            etf_power_of_two(100, false),
        ),
        (
            etf_power_of_two(100, true),
            etf_power_of_two(50, true),
            etf_power_of_two(100, true),
        ),
        (
            etf_power_of_two_plus_low(100, 255),
            etf_integer(255),
            etf_integer(255),
        ),
        (
            etf_power_of_two(200, false),
            etf_integer(-2),
            etf_power_of_two(200, false),
        ),
    ]
}

fn expected_band_rows() -> Vec<EtfTerm> {
    let invalid = compound_non_integer();
    let mut rows = band_expression_cases()
        .into_iter()
        .map(|(_, _, expected)| etf_ok(expected))
        .collect::<Vec<_>>();
    rows.push(expected_band_badarith(invalid.clone(), etf_integer(7)));
    rows.push(expected_band_badarith(etf_integer(7), invalid));
    rows.push(expected_band_badarith(
        EtfTerm::Float(erly_etf::EtfFloat::try_from(1.0).expect("finite fixture float")),
        etf_integer(7),
    ));
    rows.push(etf_power_of_two(100, false));
    rows.push(etf_atom("not_band"));
    rows
}

fn expected_bor_badarith(left: EtfTerm, right: EtfTerm) -> EtfTerm {
    EtfTerm::Tuple(vec![
        etf_atom("error"),
        etf_atom("badarith"),
        EtfTerm::Tuple(vec![
            etf_atom("erlang"),
            etf_atom("bor"),
            left,
            right,
            etf_atom("erl_erts_errors"),
        ]),
    ])
}

fn bor_expression_cases() -> Vec<(EtfTerm, EtfTerm, EtfTerm)> {
    vec![
        (etf_integer(12), etf_integer(10), etf_integer(14)),
        (etf_integer(-7), etf_integer(-3), etf_integer(-3)),
        (
            etf_power_of_two(59, false),
            etf_integer(3),
            etf_power_of_two_plus_low(59, 3),
        ),
        (
            etf_integer(3),
            etf_power_of_two(60, false),
            etf_power_of_two_plus_low(60, 3),
        ),
        (
            etf_power_of_two(100, false),
            etf_integer(255),
            etf_power_of_two_plus_low(100, 255),
        ),
        (
            etf_power_of_two(100, false),
            etf_power_of_two(100, true),
            etf_power_of_two(100, true),
        ),
        (
            etf_power_of_two(100, true),
            etf_power_of_two(50, true),
            etf_power_of_two(50, true),
        ),
        (
            etf_power_of_two(100, false),
            etf_integer(-1),
            etf_integer(-1),
        ),
    ]
}

fn expected_bor_rows() -> EtfTerm {
    let invalid = compound_non_integer();
    let float = etf_float(1.0);
    let mut rows = bor_expression_cases()
        .into_iter()
        .map(|(_, _, expected)| etf_ok(expected))
        .collect::<Vec<_>>();
    rows.push(expected_bor_badarith(invalid.clone(), etf_integer(7)));
    rows.push(expected_bor_badarith(etf_integer(7), invalid.clone()));
    rows.push(expected_bor_badarith(float.clone(), etf_integer(7)));
    rows.push(expected_bor_badarith(etf_integer(7), float));
    rows.push(etf_power_of_two_plus_low(100, 255));
    rows.push(etf_atom("not_bor"));
    etf_list(rows)
}

fn expected_bor_max_rows() -> EtfTerm {
    let max = etf_max_bignum(false);
    etf_list(vec![
        etf_ok(max),
        etf_ok(etf_max_bignum(true)),
        etf_ok(etf_integer(-1)),
    ])
}

fn expected_bsl_system_limit() -> EtfTerm {
    EtfTerm::Tuple(vec![
        etf_atom("error"),
        etf_atom("system_limit"),
        EtfTerm::Tuple(vec![
            etf_atom("erlang"),
            etf_atom("bsl"),
            etf_atom("args_preserved"),
            etf_atom("erl_erts_errors"),
        ]),
    ])
}

fn expected_bsl_width_limit_rows() -> EtfTerm {
    etf_list(vec![
        expected_bsl_system_limit(),
        expected_bsl_system_limit(),
        expected_bsl_system_limit(),
    ])
}

fn expected_bsl_badarith(left: EtfTerm, right: EtfTerm) -> EtfTerm {
    EtfTerm::Tuple(vec![
        etf_atom("error"),
        etf_atom("badarith"),
        EtfTerm::Tuple(vec![
            etf_atom("erlang"),
            etf_atom("bsl"),
            left,
            right,
            etf_atom("erl_erts_errors"),
        ]),
    ])
}

fn expected_bsl_full_system_limit(left: EtfTerm, right: EtfTerm) -> EtfTerm {
    EtfTerm::Tuple(vec![
        etf_atom("error"),
        etf_atom("system_limit"),
        EtfTerm::Tuple(vec![
            etf_atom("erlang"),
            etf_atom("bsl"),
            left,
            right,
            etf_atom("erl_erts_errors"),
        ]),
    ])
}

fn bsl_expression_cases() -> Vec<(EtfTerm, EtfTerm, EtfTerm)> {
    vec![
        (etf_integer(1), etf_integer(8), etf_integer(256)),
        (etf_integer(-1), etf_integer(8), etf_integer(-256)),
        (etf_integer(256), etf_integer(-4), etf_integer(16)),
        (etf_integer(-256), etf_integer(-4), etf_integer(-16)),
        (etf_integer(1), etf_integer(59), etf_power_of_two(59, false)),
        (etf_integer(1), etf_integer(60), etf_power_of_two(60, false)),
        (
            etf_power_of_two(100, false),
            etf_integer(50),
            etf_power_of_two(150, false),
        ),
        (
            etf_power_of_two(100, false),
            etf_integer(-50),
            etf_power_of_two(50, false),
        ),
        (
            etf_power_of_two(100, true),
            etf_integer(-50),
            etf_power_of_two(50, true),
        ),
        (etf_integer(1), etf_integer(-100), etf_integer(0)),
        (etf_integer(-1), etf_integer(-100), etf_integer(-1)),
        (etf_integer(0), etf_power_of_two(100, false), etf_integer(0)),
        (etf_integer(1), etf_power_of_two(100, true), etf_integer(0)),
        (
            etf_integer(-1),
            etf_power_of_two(100, true),
            etf_integer(-1),
        ),
        (etf_integer(0), etf_power_of_two(59, false), etf_integer(0)),
        (
            etf_integer(1),
            etf_negative_power_of_two_plus_low(59, 1),
            etf_integer(0),
        ),
        (
            etf_integer(-1),
            etf_negative_power_of_two_plus_low(59, 1),
            etf_integer(-1),
        ),
    ]
}

fn expected_bsl_rows() -> EtfTerm {
    let huge_positive = etf_power_of_two(100, false);
    let invalid = compound_non_integer();
    let float = etf_float(1.0);
    let mut rows = bsl_expression_cases()
        .into_iter()
        .map(|(_, _, expected)| etf_ok(expected))
        .collect::<Vec<_>>();
    rows.push(expected_bsl_full_system_limit(
        etf_integer(1),
        etf_power_of_two(59, false),
    ));
    rows.push(expected_bsl_full_system_limit(
        etf_integer(1),
        huge_positive.clone(),
    ));
    rows.push(expected_bsl_badarith(invalid.clone(), huge_positive));
    rows.push(expected_bsl_badarith(invalid.clone(), etf_integer(7)));
    rows.push(expected_bsl_badarith(etf_integer(7), invalid.clone()));
    rows.push(expected_bsl_badarith(float.clone(), etf_integer(7)));
    rows.push(expected_bsl_badarith(etf_integer(7), float));
    rows.push(etf_power_of_two(50, true));
    rows.push(etf_atom("not_bsl"));
    rows.push(etf_atom("not_bsl"));
    etf_list(rows)
}

fn expected_bsl_max_rows() -> EtfTerm {
    etf_list(vec![
        etf_ok(etf_power_of_two(OTP_MAX_BIGNUM_BITS - 1, false)),
        etf_ok(etf_max_bignum(false)),
        etf_ok(etf_power_of_two(OTP_MAX_BIGNUM_BITS - 1, true)),
        expected_bsl_system_limit(),
        etf_atom("not_bsl"),
    ])
}

fn expected_bsr_system_limit() -> EtfTerm {
    EtfTerm::Tuple(vec![
        etf_atom("error"),
        etf_atom("system_limit"),
        EtfTerm::Tuple(vec![
            etf_atom("erlang"),
            etf_atom("bsr"),
            etf_atom("args_preserved"),
            etf_atom("erl_erts_errors"),
        ]),
    ])
}

fn expected_bsr_badarith(left: EtfTerm, right: EtfTerm) -> EtfTerm {
    EtfTerm::Tuple(vec![
        etf_atom("error"),
        etf_atom("badarith"),
        EtfTerm::Tuple(vec![
            etf_atom("erlang"),
            etf_atom("bsr"),
            left,
            right,
            etf_atom("erl_erts_errors"),
        ]),
    ])
}

fn expected_bsr_full_system_limit(left: EtfTerm, right: EtfTerm) -> EtfTerm {
    EtfTerm::Tuple(vec![
        etf_atom("error"),
        etf_atom("system_limit"),
        EtfTerm::Tuple(vec![
            etf_atom("erlang"),
            etf_atom("bsr"),
            left,
            right,
            etf_atom("erl_erts_errors"),
        ]),
    ])
}

fn bsr_expression_cases() -> Vec<(EtfTerm, EtfTerm, EtfTerm)> {
    vec![
        (etf_integer(256), etf_integer(4), etf_integer(16)),
        (etf_integer(-256), etf_integer(4), etf_integer(-16)),
        (etf_integer(1), etf_integer(-8), etf_integer(256)),
        (etf_integer(-1), etf_integer(-8), etf_integer(-256)),
        (
            etf_power_of_two(100, false),
            etf_integer(50),
            etf_power_of_two(50, false),
        ),
        (
            etf_power_of_two(100, true),
            etf_integer(50),
            etf_power_of_two(50, true),
        ),
        (
            etf_power_of_two(100, false),
            etf_integer(-50),
            etf_power_of_two(150, false),
        ),
        (
            etf_power_of_two(100, true),
            etf_integer(-50),
            etf_power_of_two(150, true),
        ),
        (etf_integer(1), etf_integer(100), etf_integer(0)),
        (etf_integer(-1), etf_integer(100), etf_integer(-1)),
        (etf_integer(0), etf_power_of_two(100, false), etf_integer(0)),
        (etf_integer(1), etf_power_of_two(100, false), etf_integer(0)),
        (
            etf_integer(-1),
            etf_power_of_two(100, false),
            etf_integer(-1),
        ),
        (etf_integer(0), etf_power_of_two(100, true), etf_integer(0)),
        (etf_integer(0), etf_power_of_two(59, false), etf_integer(0)),
        (etf_integer(1), etf_power_of_two(59, false), etf_integer(0)),
        (
            etf_integer(-1),
            etf_power_of_two(59, false),
            etf_integer(-1),
        ),
        (
            etf_integer(0),
            etf_negative_power_of_two_plus_low(59, 1),
            etf_integer(0),
        ),
    ]
}

fn expected_bsr_rows() -> EtfTerm {
    let huge_negative = etf_power_of_two(100, true);
    let otp_boxed_negative = etf_negative_power_of_two_plus_low(59, 1);
    let invalid = compound_non_integer();
    let float = etf_float(1.0);
    let mut rows = bsr_expression_cases()
        .into_iter()
        .map(|(_, _, expected)| etf_ok(expected))
        .collect::<Vec<_>>();
    rows.push(expected_bsr_full_system_limit(
        etf_integer(1),
        otp_boxed_negative.clone(),
    ));
    rows.push(expected_bsr_full_system_limit(
        etf_integer(1),
        huge_negative,
    ));
    rows.push(expected_bsr_badarith(invalid.clone(), otp_boxed_negative));
    rows.push(expected_bsr_badarith(etf_integer(7), invalid.clone()));
    rows.push(expected_bsr_badarith(float.clone(), etf_integer(7)));
    rows.push(expected_bsr_badarith(etf_integer(7), float));
    rows.push(etf_power_of_two(50, true));
    rows.push(etf_atom("not_bsr"));
    rows.push(etf_atom("not_bsr"));
    etf_list(rows)
}

fn expected_bsr_max_rows() -> EtfTerm {
    etf_list(vec![
        etf_ok(etf_power_of_two(OTP_MAX_BIGNUM_BITS - 1, false)),
        etf_ok(etf_power_of_two(OTP_MAX_BIGNUM_BITS - 1, true)),
        etf_ok(etf_max_bignum(false)),
        expected_bsr_system_limit(),
        expected_bsr_system_limit(),
        expected_bsr_system_limit(),
        etf_atom("not_bsr"),
    ])
}

fn expected_bxor_badarith(left: EtfTerm, right: EtfTerm) -> EtfTerm {
    EtfTerm::Tuple(vec![
        etf_atom("error"),
        etf_atom("badarith"),
        EtfTerm::Tuple(vec![
            etf_atom("erlang"),
            etf_atom("bxor"),
            left,
            right,
            etf_atom("erl_erts_errors"),
        ]),
    ])
}

fn bxor_expression_cases() -> Vec<(EtfTerm, EtfTerm, EtfTerm)> {
    vec![
        (etf_integer(12), etf_integer(10), etf_integer(6)),
        (etf_integer(-7), etf_integer(-3), etf_integer(4)),
        (
            etf_power_of_two(59, false),
            etf_integer(-1),
            etf_negative_power_of_two_plus_low(59, 1),
        ),
        (
            etf_power_of_two(100, true),
            etf_integer(-1),
            etf_power_of_two_minus_one(100),
        ),
        (
            etf_power_of_two(100, true),
            etf_power_of_two(100, false),
            etf_power_of_two(101, true),
        ),
        (
            etf_power_of_two_plus_low(100, 255),
            etf_power_of_two(100, false),
            etf_integer(255),
        ),
        (
            etf_power_of_two(200, false),
            etf_integer(-2),
            etf_negative_power_of_two_plus_low(200, 2),
        ),
    ]
}

fn expected_bxor_rows() -> Vec<EtfTerm> {
    let invalid = compound_non_integer();
    let mut rows = bxor_expression_cases()
        .into_iter()
        .map(|(_, _, expected)| etf_ok(expected))
        .collect::<Vec<_>>();
    rows.push(expected_bxor_badarith(invalid.clone(), etf_integer(7)));
    rows.push(expected_bxor_badarith(etf_integer(7), invalid));
    rows.push(expected_bxor_badarith(
        EtfTerm::Float(erly_etf::EtfFloat::try_from(1.0).expect("finite fixture float")),
        etf_integer(7),
    ));
    rows.push(etf_power_of_two(101, true));
    rows.push(etf_atom("not_bxor"));
    rows
}

fn expected_bxor_max_rows() -> EtfTerm {
    etf_list(vec![
        EtfTerm::Tuple(vec![
            etf_atom("error"),
            etf_atom("system_limit"),
            EtfTerm::Tuple(vec![
                etf_atom("erlang"),
                etf_atom("bxor"),
                etf_atom("args_preserved"),
                etf_atom("erl_erts_errors"),
            ]),
        ]),
        etf_ok(etf_max_bignum_minus_one()),
        etf_atom("not_bxor"),
    ])
}

fn expected_div_badarith(left: EtfTerm, right: EtfTerm) -> EtfTerm {
    EtfTerm::Tuple(vec![
        etf_atom("error"),
        etf_atom("badarith"),
        EtfTerm::Tuple(vec![
            etf_atom("erlang"),
            etf_atom("div"),
            left,
            right,
            etf_atom("erl_erts_errors"),
        ]),
    ])
}

fn div_expression_cases() -> Vec<(EtfTerm, EtfTerm, EtfTerm)> {
    vec![
        (etf_integer(7), etf_integer(2), etf_integer(3)),
        (etf_integer(-7), etf_integer(2), etf_integer(-3)),
        (etf_integer(7), etf_integer(-2), etf_integer(-3)),
        (etf_integer(-7), etf_integer(-2), etf_integer(3)),
        (etf_integer(0), etf_integer(-7), etf_integer(0)),
        (
            etf_power_of_two(59, true),
            etf_integer(-1),
            etf_power_of_two(59, false),
        ),
        (
            etf_power_of_two(60, true),
            etf_integer(-1),
            etf_power_of_two(60, false),
        ),
        (
            etf_power_of_two(63, true),
            etf_integer(-1),
            etf_power_of_two(63, false),
        ),
        (
            etf_power_of_two(200, false),
            etf_power_of_two(100, false),
            etf_power_of_two(100, false),
        ),
        (
            etf_negative_power_of_two_plus_low(200, 5),
            etf_power_of_two(200, false),
            etf_integer(-1),
        ),
        (
            etf_power_of_two(200, false),
            etf_integer(2),
            etf_power_of_two(199, false),
        ),
        (etf_integer(7), etf_power_of_two(100, false), etf_integer(0)),
        (
            etf_power_of_two(59, true),
            etf_power_of_two(100, false),
            etf_integer(0),
        ),
    ]
}

fn expected_div_rows() -> EtfTerm {
    let invalid = compound_non_integer();
    let float = etf_float(1.0);
    let mut rows = div_expression_cases()
        .into_iter()
        .map(|(_, _, expected)| etf_ok(expected))
        .collect::<Vec<_>>();
    rows.push(expected_div_badarith(invalid.clone(), etf_integer(2)));
    rows.push(expected_div_badarith(etf_integer(7), invalid));
    rows.push(expected_div_badarith(float.clone(), etf_integer(2)));
    rows.push(expected_div_badarith(etf_integer(7), float));
    rows.push(expected_div_badarith(etf_integer(7), etf_integer(0)));
    rows.push(etf_integer(-3));
    rows.push(etf_atom("not_div"));
    rows.push(etf_atom("not_div"));
    etf_list(rows)
}

fn expected_div_max_rows() -> EtfTerm {
    let max = etf_max_bignum(false);
    let negative_max = etf_max_bignum(true);
    etf_list(vec![
        etf_ok(max.clone()),
        etf_ok(negative_max.clone()),
        etf_ok(negative_max),
        etf_ok(max.clone()),
        etf_ok(etf_integer(1)),
        EtfTerm::Tuple(vec![
            etf_atom("error"),
            etf_atom("badarith"),
            EtfTerm::Tuple(vec![
                etf_atom("erlang"),
                etf_atom("div"),
                etf_atom("args_preserved"),
                etf_atom("erl_erts_errors"),
            ]),
        ]),
    ])
}

fn expected_rem_badarith(left: EtfTerm, right: EtfTerm) -> EtfTerm {
    EtfTerm::Tuple(vec![
        etf_atom("error"),
        etf_atom("badarith"),
        EtfTerm::Tuple(vec![
            etf_atom("erlang"),
            etf_atom("rem"),
            left,
            right,
            etf_atom("erl_erts_errors"),
        ]),
    ])
}

fn rem_expression_cases() -> Vec<(EtfTerm, EtfTerm, EtfTerm)> {
    vec![
        (etf_integer(7), etf_integer(3), etf_integer(1)),
        (etf_integer(7), etf_integer(-3), etf_integer(1)),
        (etf_integer(-7), etf_integer(3), etf_integer(-1)),
        (etf_integer(-7), etf_integer(-3), etf_integer(-1)),
        (etf_integer(0), etf_integer(-7), etf_integer(0)),
        (etf_power_of_two(59, true), etf_integer(-1), etf_integer(0)),
        (etf_power_of_two(60, true), etf_integer(-1), etf_integer(0)),
        (etf_power_of_two(63, true), etf_integer(-1), etf_integer(0)),
        (
            etf_power_of_two_plus_low(200, 5),
            etf_power_of_two(100, false),
            etf_integer(5),
        ),
        (
            etf_negative_power_of_two_plus_low(200, 5),
            etf_power_of_two(100, false),
            etf_integer(-5),
        ),
        (etf_power_of_two(200, false), etf_integer(3), etf_integer(1)),
        (etf_integer(7), etf_power_of_two(100, false), etf_integer(7)),
        (
            etf_power_of_two(59, true),
            etf_power_of_two(100, false),
            etf_power_of_two(59, true),
        ),
        (
            etf_power_of_two_plus_low(100, 255),
            etf_power_of_two(100, false),
            etf_integer(255),
        ),
    ]
}

fn expected_rem_rows() -> EtfTerm {
    let invalid = compound_non_integer();
    let float = etf_float(1.0);
    let mut rows = rem_expression_cases()
        .into_iter()
        .map(|(_, _, expected)| etf_ok(expected))
        .collect::<Vec<_>>();
    rows.push(expected_rem_badarith(invalid.clone(), etf_integer(2)));
    rows.push(expected_rem_badarith(etf_integer(7), invalid.clone()));
    rows.push(expected_rem_badarith(float.clone(), etf_integer(2)));
    rows.push(expected_rem_badarith(etf_integer(7), float));
    rows.push(expected_rem_badarith(invalid.clone(), etf_integer(0)));
    rows.push(expected_rem_badarith(
        etf_power_of_two(200, false),
        etf_integer(0),
    ));
    rows.push(etf_integer(-1));
    rows.push(etf_atom("not_rem"));
    rows.push(etf_atom("not_rem"));
    etf_list(rows)
}

fn expected_rem_max_rows() -> EtfTerm {
    etf_list(vec![
        etf_ok(etf_integer(0)),
        etf_ok(etf_integer(0)),
        etf_ok(etf_integer(0)),
        etf_ok(etf_integer(0)),
        etf_ok(etf_integer(1)),
        etf_ok(etf_integer(-1)),
        etf_ok(etf_integer(0)),
        EtfTerm::Tuple(vec![
            etf_atom("error"),
            etf_atom("badarith"),
            EtfTerm::Tuple(vec![
                etf_atom("erlang"),
                etf_atom("rem"),
                etf_atom("args_preserved"),
                etf_atom("erl_erts_errors"),
            ]),
        ]),
    ])
}

fn is_map_key_compound_map() -> EtfTerm {
    EtfTerm::Map(vec![(compound_non_integer(), etf_atom("compound_key"))])
}

fn is_map_key_hamt_map() -> EtfTerm {
    EtfTerm::Map(
        (0..40)
            .map(|value| (etf_integer(value), etf_integer(value)))
            .collect(),
    )
}

fn is_map_key_expression_cases() -> Vec<(EtfTerm, EtfTerm, bool)> {
    let compound = compound_non_integer();
    let big = etf_power_of_two(100, false);
    let exact_numeric = EtfTerm::Map(vec![
        (etf_integer(1), etf_atom("integer_key")),
        (etf_float(1.0), etf_atom("float_key")),
    ]);
    let signed_zero = EtfTerm::Map(vec![
        (etf_float(0.0), etf_atom("positive_zero")),
        (etf_float(-0.0), etf_atom("negative_zero")),
    ]);
    let compound_map = is_map_key_compound_map();
    let big_map = EtfTerm::Map(vec![(big.clone(), etf_atom("big_key"))]);
    let hamt = is_map_key_hamt_map();
    vec![
        (etf_atom("missing"), EtfTerm::Map(Vec::new()), false),
        (etf_integer(1), exact_numeric.clone(), true),
        (etf_float(1.0), exact_numeric, true),
        (
            etf_float(1.0),
            EtfTerm::Map(vec![(etf_integer(1), etf_atom("integer_key"))]),
            false,
        ),
        (
            etf_integer(1),
            EtfTerm::Map(vec![(etf_float(1.0), etf_atom("float_key"))]),
            false,
        ),
        (etf_float(0.0), signed_zero.clone(), true),
        (etf_float(-0.0), signed_zero, true),
        (
            etf_float(0.0),
            EtfTerm::Map(vec![(etf_float(-0.0), etf_atom("negative_zero"))]),
            false,
        ),
        (
            etf_float(-0.0),
            EtfTerm::Map(vec![(etf_float(0.0), etf_atom("positive_zero"))]),
            false,
        ),
        (compound, compound_map, true),
        (big, big_map, true),
        (etf_integer(0), hamt.clone(), true),
        (etf_integer(39), hamt.clone(), true),
        (etf_integer(99), hamt, false),
    ]
}

fn compound_non_map_term() -> EtfTerm {
    EtfTerm::Tuple(vec![
        etf_atom("not_a_map"),
        EtfTerm::Tuple(vec![etf_atom("nested"), etf_integer(42)]),
    ])
}

fn expected_is_map_key_badmap(key: EtfTerm, map: EtfTerm) -> EtfTerm {
    EtfTerm::Tuple(vec![
        etf_atom("error"),
        EtfTerm::Tuple(vec![etf_atom("badmap"), map.clone()]),
        EtfTerm::Tuple(vec![
            etf_atom("erlang"),
            etf_atom("is_map_key"),
            key,
            map,
            etf_atom("erl_erts_errors"),
        ]),
    ])
}

fn expected_is_map_key_rows() -> EtfTerm {
    let mut rows = is_map_key_expression_cases()
        .into_iter()
        .map(|(_, _, present)| etf_ok(etf_atom(if present { "true" } else { "false" })))
        .collect::<Vec<_>>();
    rows.push(expected_is_map_key_badmap(
        compound_non_integer(),
        compound_non_map_term(),
    ));
    rows.push(etf_atom("present"));
    rows.push(etf_atom("absent"));
    rows.push(etf_atom("absent"));
    etf_list(rows)
}

fn map_get_compound_value() -> EtfTerm {
    EtfTerm::Tuple(vec![
        etf_atom("compound_value"),
        etf_list(vec![etf_integer(1), etf_integer(2)]),
    ])
}

fn map_get_success_cases() -> Vec<(EtfTerm, EtfTerm, EtfTerm)> {
    let compound = compound_non_integer();
    let compound_value = map_get_compound_value();
    let big = etf_power_of_two(100, false);
    let exact_numeric = EtfTerm::Map(vec![
        (etf_integer(1), etf_atom("integer_value")),
        (etf_float(1.0), etf_atom("float_value")),
    ]);
    let signed_zero = EtfTerm::Map(vec![
        (etf_float(0.0), etf_atom("positive_zero_value")),
        (etf_float(-0.0), etf_atom("negative_zero_value")),
    ]);
    let compound_map = EtfTerm::Map(vec![(compound.clone(), compound_value.clone())]);
    let big_map = EtfTerm::Map(vec![(big.clone(), etf_atom("big_value"))]);
    let hamt = EtfTerm::Map(
        (0..40)
            .map(|value| {
                (
                    etf_integer(value),
                    EtfTerm::Tuple(vec![etf_atom("hamt_value"), etf_integer(value)]),
                )
            })
            .collect(),
    );
    vec![
        (
            etf_integer(1),
            exact_numeric.clone(),
            etf_atom("integer_value"),
        ),
        (etf_float(1.0), exact_numeric, etf_atom("float_value")),
        (
            etf_float(0.0),
            signed_zero.clone(),
            etf_atom("positive_zero_value"),
        ),
        (
            etf_float(-0.0),
            signed_zero,
            etf_atom("negative_zero_value"),
        ),
        (compound, compound_map, compound_value),
        (big, big_map, etf_atom("big_value")),
        (
            etf_integer(0),
            hamt.clone(),
            EtfTerm::Tuple(vec![etf_atom("hamt_value"), etf_integer(0)]),
        ),
        (
            etf_integer(39),
            hamt,
            EtfTerm::Tuple(vec![etf_atom("hamt_value"), etf_integer(39)]),
        ),
    ]
}

fn map_get_missing_cases() -> Vec<(EtfTerm, EtfTerm)> {
    vec![
        (etf_atom("missing"), EtfTerm::Map(Vec::new())),
        (
            etf_float(1.0),
            EtfTerm::Map(vec![(etf_integer(1), etf_atom("integer_value"))]),
        ),
        (
            etf_integer(1),
            EtfTerm::Map(vec![(etf_float(1.0), etf_atom("float_value"))]),
        ),
        (
            etf_float(0.0),
            EtfTerm::Map(vec![(etf_float(-0.0), etf_atom("negative_zero_value"))]),
        ),
        (
            etf_float(-0.0),
            EtfTerm::Map(vec![(etf_float(0.0), etf_atom("positive_zero_value"))]),
        ),
        (
            EtfTerm::Tuple(vec![etf_atom("missing"), etf_integer(42)]),
            EtfTerm::Map(vec![(compound_non_integer(), map_get_compound_value())]),
        ),
    ]
}

fn expected_map_get_badkey(key: EtfTerm, map: EtfTerm) -> EtfTerm {
    EtfTerm::Tuple(vec![
        etf_atom("error"),
        EtfTerm::Tuple(vec![etf_atom("badkey"), key.clone()]),
        EtfTerm::Tuple(vec![
            etf_atom("erlang"),
            etf_atom("map_get"),
            key,
            map,
            etf_atom("erl_erts_errors"),
        ]),
    ])
}

fn expected_map_get_badmap(key: EtfTerm, map: EtfTerm) -> EtfTerm {
    EtfTerm::Tuple(vec![
        etf_atom("error"),
        EtfTerm::Tuple(vec![etf_atom("badmap"), map.clone()]),
        EtfTerm::Tuple(vec![
            etf_atom("erlang"),
            etf_atom("map_get"),
            key,
            map,
            etf_atom("erl_erts_errors"),
        ]),
    ])
}

fn expected_map_get_rows() -> EtfTerm {
    let mut rows = map_get_success_cases()
        .into_iter()
        .map(|(_, _, value)| etf_ok(value))
        .collect::<Vec<_>>();
    rows.extend(
        map_get_missing_cases()
            .into_iter()
            .map(|(key, map)| expected_map_get_badkey(key, map)),
    );
    rows.push(expected_map_get_badmap(
        compound_non_integer(),
        compound_non_map_term(),
    ));
    rows.push(map_get_compound_value());
    rows.push(etf_atom("absent"));
    rows.push(etf_atom("absent"));
    etf_list(rows)
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn atom(name: &str) -> Term {
    Term::atom(Atom::known(name))
}

#[cfg(feature = "term-heap-kernel-migration")]
fn atom(name: &str) -> EtfTerm {
    EtfTerm::Atom(Atom::known(name))
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn integer(value: i64) -> Term {
    Term::int(value)
}

#[cfg(feature = "term-heap-kernel-migration")]
fn integer(value: i64) -> EtfTerm {
    match value {
        0..=255 => EtfTerm::SmallInteger(value as u8),
        value => EtfTerm::Integer(i32::try_from(value).expect("fixture integer fits INTEGER_EXT")),
    }
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn flat_map() -> Term {
    Term::map_from_pairs(vec![(integer(1), integer(10)), (integer(2), integer(20))])
}

#[cfg(feature = "term-heap-kernel-migration")]
fn flat_map() -> EtfTerm {
    EtfTerm::Map(vec![(integer(1), integer(10)), (integer(2), integer(20))])
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn hamt_map() -> Term {
    Term::map_from_pairs(
        (0..40)
            .map(|value| (integer(value), integer(value * 10)))
            .collect(),
    )
}

#[cfg(feature = "term-heap-kernel-migration")]
fn hamt_map() -> EtfTerm {
    EtfTerm::Map(
        (0..40)
            .map(|value| (integer(value), integer(value * 10)))
            .collect(),
    )
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn mixed_map() -> Term {
    Term::map_from_pairs(vec![
        (integer(1), integer(10)),
        (
            atom("activated_key"),
            Term::tuple2(atom("literal"), atom("value")),
        ),
    ])
}

#[cfg(feature = "term-heap-kernel-migration")]
fn mixed_map() -> EtfTerm {
    EtfTerm::Map(vec![
        (integer(1), integer(10)),
        (
            atom("activated_key"),
            EtfTerm::Tuple(vec![atom("literal"), atom("value")]),
        ),
    ])
}

#[cfg(feature = "term-heap-kernel-migration")]
fn compound_non_map() -> EtfTerm {
    EtfTerm::Tuple(vec![
        atom("not_a_map"),
        EtfTerm::Tuple(vec![atom("nested"), integer(42)]),
    ])
}

#[cfg(feature = "term-heap-kernel-migration")]
fn compound_non_bitstring() -> EtfTerm {
    EtfTerm::Tuple(vec![
        atom("not_a_bitstring"),
        EtfTerm::Tuple(vec![atom("nested"), integer(42)]),
    ])
}

#[cfg(feature = "term-heap-kernel-migration")]
fn positive_big_index() -> EtfTerm {
    EtfTerm::BigInt(EtfBigInt {
        sign: EtfSign::Positive,
        digits: vec![0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1],
    })
}

#[cfg(feature = "term-heap-kernel-migration")]
fn expected_map_size_badmap() -> Vec<Token> {
    vec![
        Token::BeginTuple(3),
        Token::Atom("error".to_owned()),
        Token::BeginTuple(2),
        Token::Atom("badmap".to_owned()),
        Token::BeginTuple(2),
        Token::Atom("not_a_map".to_owned()),
        Token::BeginTuple(2),
        Token::Atom("nested".to_owned()),
        Token::Small(42),
        Token::End,
        Token::End,
        Token::End,
        Token::BeginTuple(4),
        Token::Atom("erlang".to_owned()),
        Token::Atom("map_size".to_owned()),
        Token::BeginTuple(2),
        Token::Atom("not_a_map".to_owned()),
        Token::BeginTuple(2),
        Token::Atom("nested".to_owned()),
        Token::Small(42),
        Token::End,
        Token::End,
        Token::Atom("erl_erts_errors".to_owned()),
        Token::End,
        Token::End,
    ]
}

#[cfg(feature = "term-heap-kernel-migration")]
fn expected_element_badarg(mut index: Vec<Token>, mut tuple: Vec<Token>) -> Vec<Token> {
    let mut expected = vec![
        Token::BeginTuple(3),
        Token::Atom("error".to_owned()),
        Token::Atom("badarg".to_owned()),
        Token::BeginTuple(5),
        Token::Atom("erlang".to_owned()),
        Token::Atom("element".to_owned()),
    ];
    expected.append(&mut index);
    expected.append(&mut tuple);
    expected.extend([
        Token::Atom("erl_erts_errors".to_owned()),
        Token::End,
        Token::End,
    ]);
    expected
}

#[cfg(feature = "term-heap-kernel-migration")]
fn expected_byte_size_badarg() -> Vec<Token> {
    vec![
        Token::BeginTuple(3),
        Token::Atom("error".to_owned()),
        Token::Atom("badarg".to_owned()),
        Token::BeginTuple(4),
        Token::Atom("erlang".to_owned()),
        Token::Atom("byte_size".to_owned()),
        Token::BeginTuple(2),
        Token::Atom("not_a_bitstring".to_owned()),
        Token::BeginTuple(2),
        Token::Atom("nested".to_owned()),
        Token::Small(42),
        Token::End,
        Token::End,
        Token::Atom("erl_erts_errors".to_owned()),
        Token::End,
        Token::End,
    ]
}

#[cfg(feature = "term-heap-kernel-migration")]
fn expected_ok(mut value: Vec<Token>) -> Vec<Token> {
    let mut expected = vec![Token::BeginTuple(2), Token::Atom("ok".to_owned())];
    expected.append(&mut value);
    expected.push(Token::End);
    expected
}

fn run_pinned_otp() -> Option<String> {
    let otp = dreamvm_test_toolchain::OtpInstallation::discover()
        .ok()?
        .root()
        .to_path_buf();
    let erl = otp.join("bin/erl");
    erl.is_file().then_some(())?;
    let fixture = dreamvm_test_fixtures::fixture_path(FIXTURE);
    let fixture_stem = fixture.with_extension("");
    let sequential = dreamvm_test_fixtures::fixture_path(SEQUENTIAL_FIXTURE);
    let sequential_stem = sequential.with_extension("");
    let eval = format!(
        "{{module,map_ops_test}} = code:load_abs(\"{}\"), \
         {{module,get_map_elements_sequential}} = code:load_abs(\"{}\"), \
         Flat = #{{1 => 10, 2 => 20}}, \
         Hamt = maps:from_list([{{I,I*10}} || I <- lists:seq(0,39)]), \
         Mixed = #{{1 => 10, activated_key => {{literal,value}}}}, \
         Sequential = #{{a => 10, b => 20}}, \
         io:format(\"~0p~n~0p~n~0p~n~0p~n~0p~n~0p~n~0p~n~0p~n\", \
         [map_ops_test:get_pair(Flat,1,2), \
          map_ops_test:get_pair(Hamt,0,39), \
          map_ops_test:get_dynamic_literal(Mixed,1), \
          map_ops_test:get_from_literal(1), \
          map_ops_test:get_pair_guarded(Hamt,0,99,sentinel), \
          get_map_elements_sequential:success(Sequential), \
          get_map_elements_sequential:partial_miss(Sequential,sentinel), \
          get_map_elements_sequential:xy_alias(Sequential)]), halt().",
        fixture_stem.display(),
        sequential_stem.display(),
    );
    let output = Command::new(erl)
        .args(["-noshell", "-eval"])
        .arg(eval)
        .output()
        .expect("run pinned OTP get_map_elements oracle");
    assert!(
        output.status.success(),
        "OTP get_map_elements oracle failed: {}",
        String::from_utf8_lossy(&output.stderr),
    );
    Some(String::from_utf8(output.stdout).expect("OTP output is UTF-8"))
}

fn run_hd_pinned_otp() -> Option<EtfTerm> {
    let otp = dreamvm_test_toolchain::OtpInstallation::discover()
        .ok()?
        .root()
        .to_path_buf();
    let erl = otp.join("bin/erl");
    erl.is_file().then_some(())?;
    let fixture = dreamvm_test_fixtures::fixture_path(FIXTURE);
    let fixture_stem = fixture.with_extension("");
    let eval = format!(
        "{{module,map_ops_test}} = code:load_abs(\"{}\"), \
         P100 = 1 bsl 100, \
         Head = {{compound_head,[1,{{nested,42}}],P100}}, \
         Improper = [Head|{{improper_tail,[tail_value]}}], \
         Nonlist = {{not_integer,{{nested,42}}}}, \
         Result = [map_ops_test:hd_result([first,second]), \
                   map_ops_test:hd_result(Improper), \
                   map_ops_test:hd_result([]), \
                   map_ops_test:hd_result(Nonlist), \
                   map_ops_test:hd_guard(Improper,Head), \
                   map_ops_test:hd_guard([],missing), \
                   map_ops_test:hd_guard(Nonlist,missing)], \
         ok = file:write_file(\"/dev/stdout\", term_to_binary(Result)), halt().",
        fixture_stem.display(),
    );
    let output = Command::new(erl)
        .args(["-noshell", "-eval"])
        .arg(eval)
        .output()
        .expect("run pinned OTP hd oracle");
    assert!(
        output.status.success(),
        "OTP hd oracle failed: {}",
        String::from_utf8_lossy(&output.stderr),
    );
    Some(erly_etf::decode_with_prefix(&output.stdout).expect("OTP hd oracle emits one ETF list"))
}

fn run_tl_pinned_otp() -> Option<EtfTerm> {
    let otp = dreamvm_test_toolchain::OtpInstallation::discover()
        .ok()?
        .root()
        .to_path_buf();
    let erl = otp.join("bin/erl");
    erl.is_file().then_some(())?;
    let fixture = dreamvm_test_fixtures::fixture_path(FIXTURE);
    let fixture_stem = fixture.with_extension("");
    let eval = format!(
        "{{module,map_ops_test}} = code:load_abs(\"{}\"), \
         P100 = 1 bsl 100, Head = {{head,[payload]}}, \
         CompoundTail = {{compound_tail,[nested,{{deep,42}}],P100}}, \
         ScalarImproper = [Head|tail_atom], \
         CompoundImproper = [Head|CompoundTail], \
         BignumImproper = [Head|P100], \
         Noncons = {{not_integer,{{nested,42}}}}, \
         Result = [map_ops_test:tl_result([first,second,third]), \
                   map_ops_test:tl_result([only]), \
                   map_ops_test:tl_result(ScalarImproper), \
                   map_ops_test:tl_result(CompoundImproper), \
                   map_ops_test:tl_result(BignumImproper), \
                   map_ops_test:tl_result([]), \
                   map_ops_test:tl_result(Noncons), \
                   map_ops_test:tl_guard(CompoundImproper,CompoundTail), \
                   map_ops_test:tl_guard([],missing), \
                   map_ops_test:tl_guard(Noncons,missing)], \
         ok = file:write_file(\"/dev/stdout\", term_to_binary(Result)), halt().",
        fixture_stem.display(),
    );
    let output = Command::new(erl)
        .args(["-noshell", "-eval"])
        .arg(eval)
        .output()
        .expect("run pinned OTP tl oracle");
    assert!(
        output.status.success(),
        "OTP tl oracle failed: {}",
        String::from_utf8_lossy(&output.stderr),
    );
    Some(erly_etf::decode_with_prefix(&output.stdout).expect("OTP tl oracle emits one ETF list"))
}

fn run_tuple_size_pinned_otp() -> Option<EtfTerm> {
    let otp = dreamvm_test_toolchain::OtpInstallation::discover()
        .ok()?
        .root()
        .to_path_buf();
    let erl = otp.join("bin/erl");
    erl.is_file().then_some(())?;
    let fixture = dreamvm_test_fixtures::fixture_path(FIXTURE);
    let fixture_stem = fixture.with_extension("");
    let eval = format!(
        "{{module,map_ops_test}} = code:load_abs(\"{}\"), \
         Nested = {{outer,{{nested,{{deep,1 bsl 100}}}},[tail]}}, \
         NonTuple = [not_tuple|{{nested,42}}], \
         Result = [map_ops_test:tuple_size_result({{}}), \
                   map_ops_test:tuple_size_result({{one}}), \
                   map_ops_test:tuple_size_result(Nested), \
                   map_ops_test:tuple_size_result(NonTuple), \
                   map_ops_test:tuple_size_guard(Nested,3), \
                   map_ops_test:tuple_size_guard(NonTuple,0)], \
         ok = file:write_file(\"/dev/stdout\", term_to_binary(Result)), halt().",
        fixture_stem.display(),
    );
    let output = Command::new(erl)
        .args(["-noshell", "-eval"])
        .arg(eval)
        .output()
        .expect("run pinned OTP tuple_size oracle");
    assert!(
        output.status.success(),
        "OTP tuple_size oracle failed: {}",
        String::from_utf8_lossy(&output.stderr),
    );
    Some(
        erly_etf::decode_with_prefix(&output.stdout)
            .expect("OTP tuple_size oracle emits one ETF list"),
    )
}

#[cfg(feature = "term-heap-kernel-migration")]
fn run_map_size_pinned_otp() -> Option<String> {
    let otp = dreamvm_test_toolchain::OtpInstallation::discover()
        .ok()?
        .root()
        .to_path_buf();
    let erl = otp.join("bin/erl");
    erl.is_file().then_some(())?;
    let fixture = dreamvm_test_fixtures::fixture_path(FIXTURE);
    let fixture_stem = fixture.with_extension("");
    let eval = format!(
        "{{module,map_ops_test}} = code:load_abs(\"{}\"), \
         Flat = #{{1 => 10, 2 => 20}}, \
         Hamt = maps:from_list([{{I,I*10}} || I <- lists:seq(0,39)]), \
         io:format(\"~0p~n~0p~n~0p~n~0p~n~0p~n\", \
         [map_ops_test:map_size_result(#{{}}), \
          map_ops_test:map_size_result(Flat), \
          map_ops_test:map_size_result(Hamt), \
          map_ops_test:map_size_result({{not_a_map,{{nested,42}}}}), \
          map_ops_test:map_size_guard({{not_a_map,{{nested,42}}}})]), halt().",
        fixture_stem.display(),
    );
    let output = Command::new(erl)
        .args(["-noshell", "-eval"])
        .arg(eval)
        .output()
        .expect("run pinned OTP map_size oracle");
    assert!(
        output.status.success(),
        "OTP map_size oracle failed: {}",
        String::from_utf8_lossy(&output.stderr),
    );
    Some(String::from_utf8(output.stdout).expect("OTP output is UTF-8"))
}

#[cfg(feature = "term-heap-kernel-migration")]
fn run_element_pinned_otp() -> Option<String> {
    let otp = dreamvm_test_toolchain::OtpInstallation::discover()
        .ok()?
        .root()
        .to_path_buf();
    let erl = otp.join("bin/erl");
    erl.is_file().then_some(())?;
    let fixture = dreamvm_test_fixtures::fixture_path(FIXTURE);
    let fixture_stem = fixture.with_extension("");
    let eval = format!(
        "{{module,map_ops_test}} = code:load_abs(\"{}\"), \
         io:format(\"~0p~n~0p~n~0p~n~0p~n~0p~n~0p~n~0p~n~0p~n~0p~n~0p~n~0p~n\", \
         [map_ops_test:element_result(1,{{first}}), \
          map_ops_test:element_result(2,{{left,{{nested,42}},right}}), \
          map_ops_test:element_result(4,{{a,b,c,last}}), \
          map_ops_test:element_result(bad_index,not_a_tuple), \
          map_ops_test:element_result(1,not_a_tuple), \
          map_ops_test:element_result(0,{{a,b}}), \
          map_ops_test:element_result(-1,{{a,b}}), \
          map_ops_test:element_result(3,{{a,b}}), \
          map_ops_test:element_result(1 bsl 80,{{a,b}}), \
          map_ops_test:element_guard(2,{{not_selected,selected}}), \
          map_ops_test:element_guard(bad_index,not_a_tuple)]), halt().",
        fixture_stem.display(),
    );
    let output = Command::new(erl)
        .args(["-noshell", "-eval"])
        .arg(eval)
        .output()
        .expect("run pinned OTP element oracle");
    assert!(
        output.status.success(),
        "OTP element oracle failed: {}",
        String::from_utf8_lossy(&output.stderr),
    );
    Some(String::from_utf8(output.stdout).expect("OTP output is UTF-8"))
}

#[cfg(feature = "term-heap-kernel-migration")]
fn run_byte_size_pinned_otp() -> Option<String> {
    let otp = dreamvm_test_toolchain::OtpInstallation::discover()
        .ok()?
        .root()
        .to_path_buf();
    let erl = otp.join("bin/erl");
    erl.is_file().then_some(())?;
    let fixture = dreamvm_test_fixtures::fixture_path(FIXTURE);
    let fixture_stem = fixture.with_extension("");
    let eval = format!(
        "{{module,map_ops_test}} = code:load_abs(\"{}\"), \
         io:format(\"~0p~n~0p~n~0p~n~0p~n~0p~n~0p~n~0p~n~0p~n\", \
         [map_ops_test:byte_size_result(<<>>), \
          map_ops_test:byte_size_result(<<1,2,3>>), \
          map_ops_test:byte_size_sub_binary(<<0,1,2,3>>), \
          map_ops_test:byte_size_tail_3(<<160>>), \
          map_ops_test:byte_size_tail_9(<<200,255>>), \
          map_ops_test:byte_size_result({{not_a_bitstring,{{nested,42}}}}), \
          map_ops_test:byte_size_guard(<<1,2>>), \
          map_ops_test:byte_size_guard({{not_a_bitstring,{{nested,42}}}})]), halt().",
        fixture_stem.display(),
    );
    let output = Command::new(erl)
        .args(["-noshell", "-eval"])
        .arg(eval)
        .output()
        .expect("run pinned OTP byte_size oracle");
    assert!(
        output.status.success(),
        "OTP byte_size oracle failed: {}",
        String::from_utf8_lossy(&output.stderr),
    );
    Some(String::from_utf8(output.stdout).expect("OTP output is UTF-8"))
}

fn run_bit_size_pinned_otp() -> Option<EtfTerm> {
    let otp = dreamvm_test_toolchain::OtpInstallation::discover()
        .ok()?
        .root()
        .to_path_buf();
    let erl = otp.join("bin/erl");
    erl.is_file().then_some(())?;
    let fixture = dreamvm_test_fixtures::fixture_path(FIXTURE);
    let fixture_stem = fixture.with_extension("");
    let eval = format!(
        "{{beam_file,binary,_,_,_,ShippedFunctions}} = \
             beam_disasm:file(code:which(binary)), \
         [ok,ok] = [ok || {{function,encode_hex1,2,_,Instructions}} \
                            <- ShippedFunctions, \
                          {{gc_bif,bit_size,{{f,0}},_, \
                                   [{{tr,_,{{t_bs_matchable,_}}}}],_}} \
                            <- Instructions], \
         [ok] = [ok || {{function,decode_hex1,1,_,Instructions}} \
                         <- ShippedFunctions, \
                       {{gc_bif,bit_size,{{f,0}},_, \
                                [{{tr,_,{{t_bs_matchable,_}}}}],_}} \
                         <- Instructions], \
         {{module,map_ops_test}} = code:load_abs(\"{}\"), \
         {{beam_file,map_ops_test,_,_,_,FixtureFunctions}} = \
             beam_disasm:file(\"{}.beam\"), \
         [ResultInstructions] = \
             [Instructions || {{function,bit_size_result,1,_,Instructions}} \
                                <- FixtureFunctions], \
         [ok] = [ok || {{gc_bif,bit_size,{{f,0}},_,_,_}} \
                         <- ResultInstructions], \
         [GuardInstructions] = \
             [Instructions || {{function,bit_size_guard,1,_,Instructions}} \
                                <- FixtureFunctions], \
         [ok] = [ok || {{gc_bif,bit_size,{{f,Fail}},_,_,_}} \
                         <- GuardInstructions, Fail =/= 0], \
         [ok,ok] = [ok || {{function,Name,1,_,Instructions}} \
                            <- FixtureFunctions, \
                          (Name =:= bit_size_tail_3) orelse \
                              (Name =:= bit_size_tail_9), \
                          {{gc_bif,bit_size,{{f,0}},_, \
                                   [{{tr,_,{{t_bs_matchable,_}}}}],_}} \
                            <- Instructions], \
         Partial3 = <<5:3>>, Partial9 = <<257:9>>, \
         Invalid = {{not_integer,{{nested,42}}}}, \
         Result = [map_ops_test:bit_size_result(<<>>), \
                   map_ops_test:bit_size_result(<<1,2,3>>), \
                   map_ops_test:bit_size_sub_binary(<<0>>), \
                   map_ops_test:bit_size_sub_binary(<<0,1,2,3>>), \
                   map_ops_test:bit_size_tail_3(<<160>>), \
                   map_ops_test:bit_size_tail_9(<<200,255>>), \
                   map_ops_test:bit_size_result(Partial3), \
                   map_ops_test:bit_size_result(Partial9), \
                   map_ops_test:bit_size_result(Invalid), \
                   map_ops_test:bit_size_guard(Partial9), \
                   map_ops_test:bit_size_guard(Invalid)], \
         ok = file:write_file(\"/dev/stdout\", term_to_binary(Result)), halt().",
        fixture_stem.display(),
        fixture_stem.display(),
    );
    let output = Command::new(erl)
        .args(["-noshell", "-eval"])
        .arg(eval)
        .output()
        .expect("run pinned OTP bit_size oracle");
    assert!(
        output.status.success(),
        "OTP bit_size oracle failed: {}",
        String::from_utf8_lossy(&output.stderr),
    );
    Some(
        erly_etf::decode_with_prefix(&output.stdout)
            .expect("OTP bit_size oracle emits one ETF list"),
    )
}

fn run_binary_part_pinned_otp() -> Option<(EtfTerm, EtfTerm, EtfTerm)> {
    let otp = dreamvm_test_toolchain::OtpInstallation::discover()
        .ok()?
        .root()
        .to_path_buf();
    let erl = otp.join("bin/erl");
    erl.is_file().then_some(())?;
    let fixture = dreamvm_test_fixtures::fixture_path(FIXTURE);
    let fixture_stem = fixture.with_extension("");
    let bitstring_fixture = dreamvm_test_fixtures::fixture_path(BITSTRING_BADARG_FIXTURE);
    let bitstring_fixture_stem = bitstring_fixture.with_extension("");
    let eval = format!(
        "{{module,map_ops_test}} = code:load_abs(\"{}\"), \
         {{module,bitstring_badarg}} = code:load_abs(\"{}\"), \
         {{beam_file,map_ops_test,_,_,_,Functions}} = \
             beam_disasm:file(\"{}.beam\"), \
         [Erlang2] = [Is || {{function,erlang_binary_part_2_result,2,_,Is}} \
                            <- Functions], \
         [ok] = [ok || {{gc_bif,binary_part,{{f,0}},_,Args,_}} <- Erlang2, \
                       length(Args) =:= 2], \
         [Erlang3] = [Is || {{function,erlang_binary_part_3_result,3,_,Is}} \
                            <- Functions], \
         [ok] = [ok || {{gc_bif,binary_part,{{f,0}},_,Args,_}} <- Erlang3, \
                       length(Args) =:= 3], \
         [Guard2] = [Is || {{function,erlang_binary_part_2_guard,3,_,Is}} \
                           <- Functions], \
         [ok] = [ok || {{gc_bif,binary_part,{{f,Fail}},_,Args,_}} <- Guard2, \
                       Fail =/= 0, length(Args) =:= 2], \
         [Guard3] = [Is || {{function,erlang_binary_part_3_guard,4,_,Is}} \
                           <- Functions], \
         [ok] = [ok || {{gc_bif,binary_part,{{f,Fail}},_,Args,_}} <- Guard3, \
                       Fail =/= 0, length(Args) =:= 3], \
         [Binary2] = [Is || {{function,binary_part_2_result,2,_,Is}} <- Functions], \
         [ok] = [ok || {{call_ext,2,{{extfunc,binary,part,2}}}} <- Binary2], \
         [Binary3] = [Is || {{function,binary_part_3_result,3,_,Is}} <- Functions], \
         [ok] = [ok || {{call_ext,3,{{extfunc,binary,part,3}}}} <- Binary3], \
         Subject = <<0,1,2,3,4,5>>, P59 = 1 bsl 59, P80 = 1 bsl 80, \
         U64Max = (1 bsl 64) - 1, \
         N80 = -P80, I64Min = -(1 bsl 63), \
         Compound = {{not_a_binary,{{nested,42}}}}, Partial = <<7:3>>, \
         Rows = [map_ops_test:erlang_binary_part_3_result(Subject,1,3), \
                 map_ops_test:erlang_binary_part_3_result(Subject,6,0), \
                 map_ops_test:erlang_binary_part_3_result(Subject,4,-2), \
                 map_ops_test:erlang_binary_part_2_result(Subject,{{1,3}}), \
                 map_ops_test:erlang_binary_part_2_result(Subject,{{4,-2}}), \
                 map_ops_test:binary_part_3_result(Subject,1,3), \
                 map_ops_test:binary_part_3_result(Subject,6,0), \
                 map_ops_test:binary_part_2_result(Subject,{{4,-2}}), \
                 map_ops_test:erlang_binary_part_3_result(Compound,0,1), \
                 map_ops_test:erlang_binary_part_3_result(Subject,-1,1), \
                 map_ops_test:erlang_binary_part_3_result(Subject,P80,0), \
                 map_ops_test:erlang_binary_part_3_result(Subject,U64Max,1), \
                 map_ops_test:erlang_binary_part_3_result(Subject,0,N80), \
                 map_ops_test:erlang_binary_part_3_result(Subject,0,I64Min), \
                 map_ops_test:erlang_binary_part_3_result(Partial,0,0), \
                 map_ops_test:erlang_binary_part_2_result(Subject,not_a_range), \
                 map_ops_test:erlang_binary_part_2_result(Subject,{{1,2,3}}), \
                 map_ops_test:erlang_binary_part_2_result(Subject,{{P59,0}}), \
                 map_ops_test:binary_part_3_result(Compound,0,1), \
                 map_ops_test:binary_part_3_result(Subject,P80,0), \
                 map_ops_test:binary_part_3_result(Subject,U64Max,1), \
                 map_ops_test:binary_part_3_result(Subject,0,I64Min), \
                 map_ops_test:binary_part_2_result(Subject,not_a_range), \
                 map_ops_test:binary_part_2_result(Subject,{{1,2,3}}), \
                 map_ops_test:binary_part_2_result(Subject,{{P59,0}}), \
                 map_ops_test:erlang_binary_part_3_guard(Subject,1,2,<<1,2>>), \
                 map_ops_test:erlang_binary_part_3_guard(Subject,P80,0,<<>>), \
                 map_ops_test:erlang_binary_part_2_guard(Subject,{{4,-2}},<<2,3>>), \
                 map_ops_test:erlang_binary_part_2_guard(Subject,not_a_range,<<>>)], \
         Unaligned = <<31:5,(binary:copy(<<255>>,66))/binary>>, \
         Thresholds = map_ops_test:binary_part_unaligned_thresholds(Unaligned), \
         Live = bitstring_badarg:binary_part_live_match_context(<<8191:13>>), \
         ok = file:write_file(\"/dev/stdout\", \
                              term_to_binary({{Rows,Thresholds,Live}})), halt().",
        fixture_stem.display(),
        bitstring_fixture_stem.display(),
        fixture_stem.display(),
    );
    let output = Command::new(erl)
        .args(["-noshell", "-eval"])
        .arg(eval)
        .output()
        .expect("run pinned OTP four-MFA binary_part oracle");
    assert!(
        output.status.success(),
        "OTP four-MFA binary_part oracle failed: {}",
        String::from_utf8_lossy(&output.stderr),
    );
    let oracle = erly_etf::decode_with_prefix(&output.stdout)
        .expect("OTP four-MFA binary_part oracle emits one ETF tuple");
    let EtfTerm::Tuple(fields) = &oracle else {
        panic!("OTP four-MFA binary_part oracle must return a tuple")
    };
    assert_eq!(fields.len(), 3);
    Some((fields[0].clone(), fields[1].clone(), fields[2].clone()))
}

fn run_is_binary_pinned_otp() -> Option<EtfTerm> {
    let otp = dreamvm_test_toolchain::OtpInstallation::discover()
        .ok()?
        .root()
        .to_path_buf();
    let erl = otp.join("bin/erl");
    erl.is_file().then_some(())?;
    let fixture = dreamvm_test_fixtures::fixture_path(FIXTURE);
    let fixture_stem = fixture.with_extension("");
    let eval = format!(
        "{{beam_file,argparse,_,_,_,ArgparseFunctions}} = \
             beam_disasm:file(code:which(argparse)), \
         [ValueInstructions] = \
             [Instructions || {{function,'-is_valid_option_help/1-fun-0-',1,_,Instructions}} \
                              <- ArgparseFunctions], \
         [ok] = [ok || {{bif,is_binary,{{f,0}},[_],_}} <- ValueInstructions], \
         {{beam_file,code,_,_,_,CodeFunctions}} = beam_disasm:file(code:which(code)), \
         [GuardInstructions] = \
             [Instructions || {{function,load_binary,3,_,Instructions}} <- CodeFunctions], \
         [ok] = [ok || {{test,is_binary,{{f,Fail}},[_]}} <- GuardInstructions, Fail =/= 0], \
         {{module,map_ops_test}} = code:load_abs(\"{}\"), \
         Partial3 = <<5:3>>, Partial9 = <<16#1ff:9>>, \
         Compound = {{not_binary,{{nested,42}}}}, \
         Result = [map_ops_test:is_binary_result(<<>>), \
                   map_ops_test:is_binary_result(<<1,2,3>>), \
                   map_ops_test:is_binary_zero_sub_binary(<<0>>), \
                   map_ops_test:is_binary_unaligned_sub_binary(<<16#d5,16#a6>>), \
                   map_ops_test:is_binary_bitstring_result(Partial3), \
                   map_ops_test:is_binary_bitstring_result(Partial9), \
                   map_ops_test:is_binary_result(Compound), \
                   map_ops_test:is_binary_guard(<<1,2>>), \
                   map_ops_test:is_binary_guard(Partial3), \
                   map_ops_test:is_binary_guard(Compound)], \
         ok = file:write_file(\"/dev/stdout\", term_to_binary(Result)), halt().",
        fixture_stem.display(),
    );
    let output = Command::new(erl)
        .args(["-noshell", "-eval"])
        .arg(eval)
        .output()
        .expect("run pinned OTP is_binary oracle");
    assert!(
        output.status.success(),
        "OTP is_binary oracle failed: {}",
        String::from_utf8_lossy(&output.stderr),
    );
    Some(
        erly_etf::decode_with_prefix(&output.stdout)
            .expect("OTP is_binary oracle emits one ETF list"),
    )
}

fn run_not_pinned_otp() -> Option<EtfTerm> {
    let otp = dreamvm_test_toolchain::OtpInstallation::discover()
        .ok()?
        .root()
        .to_path_buf();
    let erl = otp.join("bin/erl");
    erl.is_file().then_some(())?;
    let fixture = dreamvm_test_fixtures::fixture_path(FIXTURE);
    let fixture_stem = fixture.with_extension("");
    let eval = format!(
        "{{module,map_ops_test}} = code:load_abs(\"{}\"), \
         Compound = {{not_integer,{{nested,42}}}}, \
         Result = [map_ops_test:not_result(true), \
                   map_ops_test:not_result(false), \
                   map_ops_test:not_result(ok), \
                   map_ops_test:not_result(undefined), \
                   map_ops_test:not_result('TRUE'), \
                   map_ops_test:not_result(Compound), \
                   map_ops_test:not_result(42), \
                   map_ops_test:not_guard(true,false), \
                   map_ops_test:not_guard(false,true), \
                   map_ops_test:not_guard(ok,false), \
                   map_ops_test:not_guard(Compound,false)], \
         ok = file:write_file(\"/dev/stdout\", term_to_binary(Result)), halt().",
        fixture_stem.display(),
    );
    let output = Command::new(erl)
        .args(["-noshell", "-eval"])
        .arg(eval)
        .output()
        .expect("run pinned OTP not oracle");
    assert!(
        output.status.success(),
        "OTP not oracle failed: {}",
        String::from_utf8_lossy(&output.stderr),
    );
    Some(erly_etf::decode_with_prefix(&output.stdout).expect("OTP not oracle emits one ETF list"))
}

fn run_and_pinned_otp() -> Option<EtfTerm> {
    let otp = dreamvm_test_toolchain::OtpInstallation::discover()
        .ok()?
        .root()
        .to_path_buf();
    let erl = otp.join("bin/erl");
    erl.is_file().then_some(())?;
    let fixture = dreamvm_test_fixtures::fixture_path(FIXTURE);
    let fixture_stem = fixture.with_extension("");
    let eval = format!(
        "{{module,map_ops_test}} = code:load_abs(\"{}\"), \
         Compound = {{not_integer,{{nested,42}}}}, \
         Result = [map_ops_test:and_result(true,true), \
                   map_ops_test:and_result(true,false), \
                   map_ops_test:and_result(false,true), \
                   map_ops_test:and_result(false,false), \
                   map_ops_test:and_result(ok,false), \
                   map_ops_test:and_result(false,ok), \
                   map_ops_test:and_result(Compound,false), \
                   map_ops_test:and_result(false,Compound), \
                   map_ops_test:and_guard(true,true,true), \
                   map_ops_test:and_guard(true,false,false), \
                   map_ops_test:and_guard(false,true,false), \
                   map_ops_test:and_guard(false,false,false), \
                   map_ops_test:and_guard(ok,false,false), \
                   map_ops_test:and_guard(false,ok,false), \
                   map_ops_test:and_guard(Compound,false,false), \
                   map_ops_test:and_guard(false,Compound,false)], \
         ok = file:write_file(\"/dev/stdout\", term_to_binary(Result)), halt().",
        fixture_stem.display(),
    );
    let output = Command::new(erl)
        .args(["-noshell", "-eval"])
        .arg(eval)
        .output()
        .expect("run pinned OTP and oracle");
    assert!(
        output.status.success(),
        "OTP and oracle failed: {}",
        String::from_utf8_lossy(&output.stderr),
    );
    Some(erly_etf::decode_with_prefix(&output.stdout).expect("OTP and oracle emits one ETF list"))
}

fn run_or_pinned_otp() -> Option<EtfTerm> {
    let otp = dreamvm_test_toolchain::OtpInstallation::discover()
        .ok()?
        .root()
        .to_path_buf();
    let erl = otp.join("bin/erl");
    erl.is_file().then_some(())?;
    let fixture = dreamvm_test_fixtures::fixture_path(FIXTURE);
    let fixture_stem = fixture.with_extension("");
    let eval = format!(
        "{{beam_file,inet6_udp,_,_,_,ShippedFunctions}} = \
             beam_disasm:file(code:which(inet6_udp)), \
         [OpenInstructions] = \
             [Instructions || {{function,open,2,_,Instructions}} <- ShippedFunctions], \
         [ok,ok] = [ok || {{bif,'or',{{f,0}},_,_}} <- OpenInstructions], \
         {{module,map_ops_test}} = code:load_abs(\"{}\"), \
         Compound = {{not_integer,{{nested,42}}}}, \
         Result = [map_ops_test:or_result(true,true), \
                   map_ops_test:or_result(true,false), \
                   map_ops_test:or_result(false,true), \
                   map_ops_test:or_result(false,false), \
                   map_ops_test:or_result(true,ok), \
                   map_ops_test:or_result(ok,true), \
                   map_ops_test:or_result(false,ok), \
                   map_ops_test:or_result(ok,false), \
                   map_ops_test:or_result(true,Compound), \
                   map_ops_test:or_result(Compound,true), \
                   map_ops_test:or_result(false,Compound), \
                   map_ops_test:or_result(Compound,false), \
                   map_ops_test:or_guard(true,true,true), \
                   map_ops_test:or_guard(true,false,true), \
                   map_ops_test:or_guard(false,true,true), \
                   map_ops_test:or_guard(false,false,false), \
                   map_ops_test:or_guard(true,ok,true), \
                   map_ops_test:or_guard(ok,true,true), \
                   map_ops_test:or_guard(false,ok,false), \
                   map_ops_test:or_guard(ok,false,false), \
                   map_ops_test:or_guard(true,Compound,true), \
                   map_ops_test:or_guard(Compound,true,true)], \
         ok = file:write_file(\"/dev/stdout\", term_to_binary(Result)), halt().",
        fixture_stem.display(),
    );
    let output = Command::new(erl)
        .args(["-noshell", "-eval"])
        .arg(eval)
        .output()
        .expect("run pinned OTP or oracle");
    assert!(
        output.status.success(),
        "OTP or oracle failed: {}",
        String::from_utf8_lossy(&output.stderr),
    );
    Some(erly_etf::decode_with_prefix(&output.stdout).expect("OTP or oracle emits one ETF list"))
}

fn assert_pinned_erl_anno_is_list_routes(erl: &std::path::Path) {
    let eval = "{beam_file,erl_anno,_,_,_,Functions} = beam_disasm:file(code:which(erl_anno)), \
         {function,is_string,1,_,ValueCode} = lists:keyfind(is_string,2,Functions), \
         true = lists:any(fun({bif,is_list,{f,0},[_],_}) -> true; (_) -> false end, \
                          ValueCode), \
         {function,set,3,_,GuardCode} = lists:keyfind(set,2,Functions), \
         true = lists:any(fun({test,is_list,{f,Fail},[_]}) when Fail =/= 0 -> true; \
                             (_) -> false \
                          end, GuardCode), \
         halt().";
    let output = Command::new(erl)
        .args(["-noshell", "-eval", eval])
        .output()
        .expect("disassemble pinned erl_anno is_list routes");
    assert!(
        output.status.success(),
        "pinned erl_anno lost its Bif1 value or IsList guard route: {}",
        String::from_utf8_lossy(&output.stderr),
    );
}

fn run_is_list_pinned_otp() -> Option<EtfTerm> {
    let otp = dreamvm_test_toolchain::OtpInstallation::discover()
        .ok()?
        .root()
        .to_path_buf();
    let erl = otp.join("bin/erl");
    erl.is_file().then_some(())?;
    assert_pinned_erl_anno_is_list_routes(&erl);
    let fixture = dreamvm_test_fixtures::fixture_path(FIXTURE);
    let fixture_stem = fixture.with_extension("");
    let eval = format!(
        "{{module,map_ops_test}} = code:load_abs(\"{}\"), \
         P80 = 1 bsl 80, \
         Proper = [one,two], \
         ScalarImproper = [head|scalar_tail], \
         CompoundImproper = [{{compound_head,P80}}|{{compound_tail,[1,2]}}], \
         GuardCompoundImproper = [{{nested}}|#{{tail=>42}}], \
         Result = [map_ops_test:is_list_result([]), \
                   map_ops_test:is_list_result(Proper), \
                   map_ops_test:is_list_result(ScalarImproper), \
                   map_ops_test:is_list_result(CompoundImproper), \
                   map_ops_test:is_list_result(ok), \
                   map_ops_test:is_list_result(P80), \
                   map_ops_test:is_list_result(1.5), \
                   map_ops_test:is_list_result({{tuple,42}}), \
                   map_ops_test:is_list_result(#{{key=>value}}), \
                   map_ops_test:is_list_result(<<1,2,3>>), \
                   map_ops_test:is_list_result(<<5:3>>), \
                   map_ops_test:is_list_guard([]), \
                   map_ops_test:is_list_guard([item]), \
                   map_ops_test:is_list_guard([head|tail]), \
                   map_ops_test:is_list_guard(GuardCompoundImproper), \
                   map_ops_test:is_list_guard({{not_list}}), \
                   map_ops_test:is_list_guard(<<5:3>>)], \
         ok = file:write_file(\"/dev/stdout\", term_to_binary(Result)), halt().",
        fixture_stem.display(),
    );
    let output = Command::new(erl)
        .args(["-noshell", "-eval"])
        .arg(eval)
        .output()
        .expect("run pinned OTP is_list oracle");
    assert!(
        output.status.success(),
        "OTP is_list oracle failed: {}",
        String::from_utf8_lossy(&output.stderr),
    );
    Some(
        erly_etf::decode_with_prefix(&output.stdout)
            .expect("OTP is_list oracle emits one ETF list"),
    )
}

fn run_is_integer_pinned_otp() -> Option<EtfTerm> {
    let otp = dreamvm_test_toolchain::OtpInstallation::discover()
        .ok()?
        .root()
        .to_path_buf();
    let erl = otp.join("bin/erl");
    erl.is_file().then_some(())?;
    let fixture = dreamvm_test_fixtures::fixture_path(FIXTURE);
    let fixture_stem = fixture.with_extension("");
    let eval = format!(
        "{{module,map_ops_test}} = code:load_abs(\"{}\"), \
         P59 = 1 bsl 59, P80 = 1 bsl 80, \
         Improper = [head|tail], Tuple = {{tuple,42}}, Map = #{{key=>value}}, \
         Result = [map_ops_test:is_integer_result(0), \
                   map_ops_test:is_integer_result(17), \
                   map_ops_test:is_integer_result(-17), \
                   map_ops_test:is_integer_result(P59), \
                   map_ops_test:is_integer_result(P80), \
                   map_ops_test:is_integer_result(-P80), \
                   map_ops_test:is_integer_result(1.5), \
                   map_ops_test:is_integer_result(ok), \
                   map_ops_test:is_integer_result([]), \
                   map_ops_test:is_integer_result([item]), \
                   map_ops_test:is_integer_result(Improper), \
                   map_ops_test:is_integer_result(Tuple), \
                   map_ops_test:is_integer_result(Map), \
                   map_ops_test:is_integer_result(<<1,2,3>>), \
                   map_ops_test:is_integer_result(<<5:3>>), \
                   map_ops_test:is_integer_guard(P80), \
                   map_ops_test:is_integer_guard(-17), \
                   map_ops_test:is_integer_guard(1.5), \
                   map_ops_test:is_integer_guard(Tuple), \
                   map_ops_test:is_integer_guard(<<5:3>>)], \
         ok = file:write_file(\"/dev/stdout\", term_to_binary(Result)), halt().",
        fixture_stem.display(),
    );
    let output = Command::new(erl)
        .args(["-noshell", "-eval"])
        .arg(eval)
        .output()
        .expect("run pinned OTP is_integer oracle");
    assert!(
        output.status.success(),
        "OTP is_integer oracle failed: {}",
        String::from_utf8_lossy(&output.stderr),
    );
    Some(
        erly_etf::decode_with_prefix(&output.stdout)
            .expect("OTP is_integer oracle emits one ETF list"),
    )
}

fn assert_pinned_erl_eval_is_number_routes(erl: &std::path::Path) {
    let eval = "{beam_file,erl_eval,_,_,_,Functions} = beam_disasm:file(code:which(erl_eval)), \
         {function,is_constant_expr,1,_,ValueCode} = \
             lists:keyfind(is_constant_expr,2,Functions), \
         true = lists:any(fun({bif,is_number,{f,0},[_],_}) -> true; \
                             (_) -> false \
                          end, ValueCode), \
         {function,eval_expr,1,_,GuardCode} = lists:keyfind(eval_expr,2,Functions), \
         true = lists:any(fun({test,is_number,{f,Fail},[_]}) when Fail =/= 0 -> true; \
                             (_) -> false \
                          end, GuardCode), \
         halt().";
    let output = Command::new(erl)
        .args(["-noshell", "-eval", eval])
        .output()
        .expect("disassemble pinned erl_eval is_number routes");
    assert!(
        output.status.success(),
        "pinned erl_eval lost its Bif1 value or IsNumber guard route: {}",
        String::from_utf8_lossy(&output.stderr),
    );
}

fn run_is_number_pinned_otp() -> Option<EtfTerm> {
    let otp = dreamvm_test_toolchain::OtpInstallation::discover()
        .ok()?
        .root()
        .to_path_buf();
    let erl = otp.join("bin/erl");
    erl.is_file().then_some(())?;
    assert_pinned_erl_eval_is_number_routes(&erl);
    let fixture = dreamvm_test_fixtures::fixture_path(FIXTURE);
    let fixture_stem = fixture.with_extension("");
    let eval = format!(
        "{{module,map_ops_test}} = code:load_abs(\"{}\"), \
         P59 = 1 bsl 59, N59M1 = -P59 - 1, P80 = 1 bsl 80, \
         Improper = [head|tail], Tuple = {{tuple,42}}, Map = #{{key=>value}}, \
         Result = [map_ops_test:is_number_result(0), \
                   map_ops_test:is_number_result(17), \
                   map_ops_test:is_number_result(-17), \
                   map_ops_test:is_number_result(P59), \
                   map_ops_test:is_number_result(N59M1), \
                   map_ops_test:is_number_result(P80), \
                   map_ops_test:is_number_result(-P80), \
                   map_ops_test:is_number_result(1.5), \
                   map_ops_test:is_number_result(-0.0), \
                   map_ops_test:is_number_result(ok), \
                   map_ops_test:is_number_result(true), \
                   map_ops_test:is_number_result([]), \
                   map_ops_test:is_number_result([item]), \
                   map_ops_test:is_number_result(Improper), \
                   map_ops_test:is_number_result(Tuple), \
                   map_ops_test:is_number_result(Map), \
                   map_ops_test:is_number_result(<<1,2,3>>), \
                   map_ops_test:is_number_result(<<5:3>>), \
                   map_ops_test:is_number_guard(P80), \
                   map_ops_test:is_number_guard(-0.0), \
                   map_ops_test:is_number_guard(Tuple), \
                   map_ops_test:is_number_guard(<<5:3>>)], \
         ok = file:write_file(\"/dev/stdout\", term_to_binary(Result)), halt().",
        fixture_stem.display(),
    );
    let output = Command::new(erl)
        .args(["-noshell", "-eval"])
        .arg(eval)
        .output()
        .expect("run pinned OTP is_number oracle");
    assert!(
        output.status.success(),
        "OTP is_number oracle failed: {}",
        String::from_utf8_lossy(&output.stderr),
    );
    Some(
        erly_etf::decode_with_prefix(&output.stdout)
            .expect("OTP is_number oracle emits one ETF list"),
    )
}

fn assert_pinned_qlc_pt_is_tuple_routes(erl: &std::path::Path) {
    let eval = "{beam_file,qlc_pt,_,_,_,Functions} = beam_disasm:file(code:which(qlc_pt)), \
         {function,is_bindable,1,_,ValueCode} = lists:keyfind(is_bindable,2,Functions), \
         true = lists:any(fun({bif,is_tuple,{f,0},[_],_}) -> true; \
                             (_) -> false \
                          end, ValueCode), \
         {function,integers,2,_,GuardCode} = lists:keyfind(integers,2,Functions), \
         true = lists:any(fun({test,is_tuple,{f,Fail},[_]}) when Fail =/= 0 -> true; \
                             (_) -> false \
                          end, GuardCode), \
         halt().";
    let output = Command::new(erl)
        .args(["-noshell", "-eval", eval])
        .output()
        .expect("disassemble pinned qlc_pt is_tuple routes");
    assert!(
        output.status.success(),
        "pinned qlc_pt lost its Bif1 value or IsTuple guard route: {}",
        String::from_utf8_lossy(&output.stderr),
    );
}

fn run_is_tuple_pinned_otp() -> Option<EtfTerm> {
    let otp = dreamvm_test_toolchain::OtpInstallation::discover()
        .ok()?
        .root()
        .to_path_buf();
    let erl = otp.join("bin/erl");
    erl.is_file().then_some(())?;
    assert_pinned_qlc_pt_is_tuple_routes(&erl);
    let fixture = dreamvm_test_fixtures::fixture_path(FIXTURE);
    let fixture_stem = fixture.with_extension("");
    let eval = format!(
        "{{module,map_ops_test}} = code:load_abs(\"{}\"), \
         P80 = 1 bsl 80, Improper = [head|tail], \
         Nested = {{outer,{{inner,42}},[item]}}, Map = #{{key=>value}}, \
         Result = [map_ops_test:is_tuple_result({{}}), \
                   map_ops_test:is_tuple_result({{one}}), \
                   map_ops_test:is_tuple_result(Nested), \
                   map_ops_test:is_tuple_result(ok), \
                   map_ops_test:is_tuple_result(17), \
                   map_ops_test:is_tuple_result(P80), \
                   map_ops_test:is_tuple_result(-0.0), \
                   map_ops_test:is_tuple_result([]), \
                   map_ops_test:is_tuple_result([item]), \
                   map_ops_test:is_tuple_result(Improper), \
                   map_ops_test:is_tuple_result(Map), \
                   map_ops_test:is_tuple_result(<<1,2,3>>), \
                   map_ops_test:is_tuple_result(<<5:3>>), \
                   map_ops_test:is_tuple_result(make_ref()), \
                   map_ops_test:is_tuple_native_record_result(), \
                   map_ops_test:is_tuple_fun_result(), \
                   map_ops_test:is_tuple_pid_result(), \
                   map_ops_test:is_tuple_guard({{}}), \
                   map_ops_test:is_tuple_guard({{outer,{{inner}}}}), \
                   map_ops_test:is_tuple_guard(ok), \
                   map_ops_test:is_tuple_guard([item]), \
                   map_ops_test:is_tuple_guard(Map)], \
         ok = file:write_file(\"/dev/stdout\", term_to_binary(Result)), halt().",
        fixture_stem.display(),
    );
    let output = Command::new(erl)
        .args(["-noshell", "-eval"])
        .arg(eval)
        .output()
        .expect("run pinned OTP is_tuple oracle");
    assert!(
        output.status.success(),
        "OTP is_tuple oracle failed: {}",
        String::from_utf8_lossy(&output.stderr),
    );
    Some(
        erly_etf::decode_with_prefix(&output.stdout)
            .expect("OTP is_tuple oracle emits one ETF list"),
    )
}

fn assert_pinned_erl_scan_list_to_atom_routes(erl: &std::path::Path) {
    let eval = "{beam_file,erl_scan,_,_,_,Functions} = beam_disasm:file(code:which(erl_scan)), \
         {value,{function,scan_qatom,6,_,CallExtCode}} = \
             lists:search(fun({function,scan_qatom,6,_,_}) -> true; \
                             (_) -> false \
                          end, Functions), \
         true = lists:any(fun({call_ext,1,{extfunc,erlang,list_to_atom,1}}) -> true; \
                             (_) -> false \
                          end, CallExtCode), \
         {value,{function,scan_sigil_prefix,6,_,GcBifCode}} = \
             lists:search(fun({function,scan_sigil_prefix,6,_,_}) -> true; \
                             (_) -> false \
                          end, Functions), \
         true = lists:any(fun({gc_bif,list_to_atom,{f,Fail},1,[_],_}) \
                                when Fail =/= 0 -> true; \
                             (_) -> false \
                          end, GcBifCode), \
         halt().";
    let output = Command::new(erl)
        .args(["-noshell", "-eval", eval])
        .output()
        .expect("disassemble pinned erl_scan list_to_atom routes");
    assert!(
        output.status.success(),
        "pinned erl_scan lost its CallExt1 or GcBif1 fail-label list_to_atom route: {}",
        String::from_utf8_lossy(&output.stderr),
    );
}

fn run_list_to_atom_pinned_otp() -> Option<EtfTerm> {
    let otp = dreamvm_test_toolchain::OtpInstallation::discover()
        .ok()?
        .root()
        .to_path_buf();
    let erl = otp.join("bin/erl");
    erl.is_file().then_some(())?;
    assert_pinned_erl_scan_list_to_atom_routes(&erl);
    let fixture = dreamvm_test_fixtures::fixture_path(FIXTURE);
    let fixture_stem = fixture.with_extension("");
    let eval = format!(
        "{{module,map_ops_test}} = code:load_abs(\"{}\"), \
         Ascii = \"{}\", Nul = [0], Unicode = [16#03bb,16#1f642], \
         Max = lists:duplicate(255,16#1f642), \
         Overlong = lists:duplicate(256,16#1f642), \
         Malformed = lists:duplicate(255,$a) ++ [malformed_256th], \
         Improper255 = lists:duplicate(255,$a) ++ improper_tail, \
         BadCodepoint = [16#110000], Negative = [-1], Surrogate = [16#d800], \
         NonSmall = [1 bsl 80], Improper = [$a|improper_tail], \
         NonList = {{not_a_charlist,42}}, \
         Repeat = \"{}\", \
         Result = [map_ops_test:list_to_atom_gc_bif([]), \
                   map_ops_test:list_to_atom_result(Ascii), \
                   map_ops_test:list_to_atom_gc_bif(Nul), \
                   map_ops_test:list_to_atom_gc_bif(Unicode), \
                   map_ops_test:list_to_atom_gc_bif(Max), \
                   map_ops_test:list_to_atom_gc_bif(Overlong), \
                   map_ops_test:list_to_atom_gc_bif(Malformed), \
                   map_ops_test:list_to_atom_result(Improper255), \
                   map_ops_test:list_to_atom_gc_bif(BadCodepoint), \
                   map_ops_test:list_to_atom_gc_bif(Negative), \
                   map_ops_test:list_to_atom_gc_bif(Surrogate), \
                   map_ops_test:list_to_atom_gc_bif(NonSmall), \
                   map_ops_test:list_to_atom_result(Improper), \
                   map_ops_test:list_to_atom_gc_bif(NonList), \
                   map_ops_test:list_to_atom_repeat(Repeat)], \
         ok = file:write_file(\"/dev/stdout\", term_to_binary(Result)), halt().",
        fixture_stem.display(),
        LIST_TO_ATOM_ASCII_NAME,
        LIST_TO_ATOM_REPEAT_NAME,
    );
    let output = Command::new(erl)
        .args(["-noshell", "-eval"])
        .arg(eval)
        .output()
        .expect("run pinned OTP list_to_atom oracle");
    assert!(
        output.status.success(),
        "OTP list_to_atom oracle failed: {}",
        String::from_utf8_lossy(&output.stderr),
    );
    Some(
        erly_etf::decode_with_prefix(&output.stdout)
            .expect("OTP list_to_atom oracle emits one ETF list"),
    )
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn run_is_function_invalid_guard_pinned_otp() -> Option<EtfTerm> {
    let otp = dreamvm_test_toolchain::OtpInstallation::discover()
        .ok()?
        .root()
        .to_path_buf();
    let erl = otp.join("bin/erl");
    erl.is_file().then_some(())?;
    let fixture = dreamvm_test_fixtures::fixture_path(FIXTURE);
    let fixture_stem = fixture.with_extension("");
    let eval = format!(
        "{{module,map_ops_test}} = code:load_abs(\"{}\"), \
         Compound = {{not_function,{{nested,42}}}}, P59 = 1 bsl 59, \
         Result = [map_ops_test:is_function_arity_guard_probe(Compound,P59), \
                   map_ops_test:is_function_arity_guard_probe(Compound,not_an_arity)], \
         ok = file:write_file(\"/dev/stdout\", term_to_binary(Result)), halt().",
        fixture_stem.display(),
    );
    let output = Command::new(erl)
        .args(["-noshell", "-eval"])
        .arg(eval)
        .output()
        .expect("run pinned OTP invalid is_function/2 guard oracle");
    assert!(
        output.status.success(),
        "OTP invalid is_function/2 guard oracle failed: {}",
        String::from_utf8_lossy(&output.stderr),
    );
    Some(
        erly_etf::decode_with_prefix(&output.stdout)
            .expect("OTP invalid is_function/2 guard oracle emits one ETF list"),
    )
}

fn run_is_function_arity_pinned_otp() -> Option<EtfTerm> {
    let otp = dreamvm_test_toolchain::OtpInstallation::discover()
        .ok()?
        .root()
        .to_path_buf();
    let erl = otp.join("bin/erl");
    erl.is_file().then_some(())?;
    let fixture = dreamvm_test_fixtures::fixture_path(FIXTURE);
    let fixture_stem = fixture.with_extension("");
    let eval = format!(
        "{{beam_file,argparse,_,_,_,ShippedFunctions}} = \
             beam_disasm:file(code:which(argparse)), \
         [ValueInstructions] = \
             [Instructions || {{function,is_valid_option_help,1,_,Instructions}} \
                              <- ShippedFunctions], \
         [ok] = [ok || {{bif,is_function,{{f,0}},[_,{{integer,0}}],_}} \
                         <- ValueInstructions], \
         [GuardInstructions] = \
             [Instructions || {{function,validate_command,2,_,Instructions}} \
                              <- ShippedFunctions], \
         [ok] = [ok || {{test,is_function2,{{f,Fail}},[_,{{integer,1}}]}} \
                         <- GuardInstructions, Fail =/= 0], \
         {{module,map_ops_test}} = code:load_abs(\"{}\"), \
         Compound = {{not_integer,{{nested,42}}}}, \
         P59 = 1 bsl 59, P80 = 1 bsl 80, \
         N59Beyond = -P59 - 1, \
         Result = [map_ops_test:is_function_local_result(1), \
                   map_ops_test:is_function_local_result(0), \
                   map_ops_test:is_function_external_result(1), \
                   map_ops_test:is_function_external_result(0), \
                   map_ops_test:is_function_local_result(256), \
                   map_ops_test:is_function_external_result(P59), \
                   map_ops_test:is_function_local_result(P80), \
                   map_ops_test:is_function_arity_result(Compound,1), \
                   map_ops_test:is_function_arity_result(Compound,-1), \
                   map_ops_test:is_function_arity_result(Compound,N59Beyond), \
                   map_ops_test:is_function_arity_result(Compound,-P80), \
                   map_ops_test:is_function_arity_result(Compound,not_an_arity), \
                   map_ops_test:is_function_local_guard(1), \
                   map_ops_test:is_function_local_guard(0), \
                   map_ops_test:is_function_external_guard(1), \
                   map_ops_test:is_function_external_guard(0), \
                   map_ops_test:is_function_arity_guard_probe(Compound,P59), \
                   map_ops_test:is_function_arity_guard_probe(Compound,not_an_arity), \
                   map_ops_test:is_function_local_fixed_guard(), \
                   map_ops_test:is_function_arity_fixed_guard(Compound)], \
         ok = file:write_file(\"/dev/stdout\", term_to_binary(Result)), halt().",
        fixture_stem.display(),
    );
    let output = Command::new(erl)
        .args(["-noshell", "-eval"])
        .arg(eval)
        .output()
        .expect("run pinned OTP is_function/2 oracle");
    assert!(
        output.status.success(),
        "OTP is_function/2 oracle failed: {}",
        String::from_utf8_lossy(&output.stderr),
    );
    Some(
        erly_etf::decode_with_prefix(&output.stdout)
            .expect("OTP is_function/2 oracle emits one ETF list"),
    )
}

fn run_is_integer_range_pinned_otp() -> Option<EtfTerm> {
    let otp = dreamvm_test_toolchain::OtpInstallation::discover()
        .ok()?
        .root()
        .to_path_buf();
    let erl = otp.join("bin/erl");
    erl.is_file().then_some(())?;
    let fixture = dreamvm_test_fixtures::fixture_path(FIXTURE);
    let fixture_stem = fixture.with_extension("");
    let eval = format!(
        "{{beam_file,inet_db,_,_,_,ShippedFunctions}} = \
             beam_disasm:file(code:which(inet_db)), \
         [ShippedInstructions] = \
             [Instructions || {{function,crypto_rand_range,1,_,Instructions}} \
                              <- ShippedFunctions], \
         [ok] = [ok || {{bif,is_integer,{{f,0}},Args,_}} <- ShippedInstructions, \
                        length(Args) =:= 3], \
         {{module,map_ops_test}} = code:load_abs(\"{}\"), \
         P59 = 1 bsl 59, P80 = 1 bsl 80, P100 = 1 bsl 100, \
         Max = erlang:system_info(max_integer), Compound = {{not_integer,{{nested,42}}}}, \
         Cases = [{{0,0,0}}, {{5,5,9}}, {{9,5,9}}, {{4,5,9}}, {{10,5,9}}, \
                  {{5,9,5}}, {{-5,-10,-1}}, {{-11,-10,-1}}, \
                  {{P59,P59,P80}}, {{-P59,-P80,-P59}}, \
                  {{P80,-P80,P80}}, {{-P80,-P80,P80}}, {{0,-P80,P80}}, \
                  {{P100,-P80,P80}}, {{5.0,-P80,P80}}, {{Compound,-P80,P80}}, \
                  {{Max,-Max,Max}}, {{-Max,-Max,Max}}, {{Max,Max,Max}}, \
                  {{-Max,-Max,-Max}}], \
         BadCases = [{{5,bad_lower,10}}, {{5,0,10.0}}, \
                     {{Compound,bad_lower,P80}}, \
                     {{Compound,-P80,[bad_upper]}}], \
         GuardCases = [{{5,0,10}}, {{P59,P59,P80}}, {{-P80,-P80,-P59}}, \
                       {{11,0,10}}, {{Compound,-P80,P80}}, {{5,10,0}}, \
                       {{Compound,bad_lower,P80}}, {{Compound,-P80,bad_upper}}], \
         Result = [map_ops_test:is_integer_range_result(V,L,U) \
                   || {{V,L,U}} <- Cases ++ BadCases] ++ \
                  [map_ops_test:is_integer_range_guard(V,L,U) \
                   || {{V,L,U}} <- GuardCases], \
         ok = file:write_file(\"/dev/stdout\", term_to_binary(Result)), halt().",
        fixture_stem.display(),
    );
    let output = Command::new(erl)
        .args(["-noshell", "-eval"])
        .arg(eval)
        .output()
        .expect("run pinned OTP is_integer/3 oracle");
    assert!(
        output.status.success(),
        "OTP is_integer/3 oracle failed: {}",
        String::from_utf8_lossy(&output.stderr),
    );
    Some(
        erly_etf::decode_with_prefix(&output.stdout)
            .expect("OTP is_integer/3 oracle emits one ETF list"),
    )
}

fn run_is_atom_pinned_otp() -> Option<EtfTerm> {
    let otp = dreamvm_test_toolchain::OtpInstallation::discover()
        .ok()?
        .root()
        .to_path_buf();
    let erl = otp.join("bin/erl");
    erl.is_file().then_some(())?;
    let fixture = dreamvm_test_fixtures::fixture_path(FIXTURE);
    let fixture_stem = fixture.with_extension("");
    let eval = format!(
        "{{module,map_ops_test}} = code:load_abs(\"{}\"), \
         P59 = 1 bsl 59, P80 = 1 bsl 80, \
         Utf = binary_to_atom(<<206,187>>,utf8), \
         Long = list_to_atom(lists:duplicate(255,$a)), \
         Improper = [head|tail], Tuple = {{tuple,42}}, Map = #{{key=>value}}, \
         Result = [map_ops_test:is_atom_result(ok), \
                   map_ops_test:is_atom_result(true), \
                   map_ops_test:is_atom_result(false), \
                   map_ops_test:is_atom_result(undefined), \
                   map_ops_test:is_atom_result('TRUE'), \
                   map_ops_test:is_atom_result(''), \
                   map_ops_test:is_atom_result(Utf), \
                   map_ops_test:is_atom_result(Long), \
                   map_ops_test:is_atom_result([]), \
                   map_ops_test:is_atom_result(0), \
                   map_ops_test:is_atom_result(P59), \
                   map_ops_test:is_atom_result(P80), \
                   map_ops_test:is_atom_result(1.5), \
                   map_ops_test:is_atom_result([item]), \
                   map_ops_test:is_atom_result(Improper), \
                   map_ops_test:is_atom_result(Tuple), \
                   map_ops_test:is_atom_result(Map), \
                   map_ops_test:is_atom_result(<<1,2,3>>), \
                   map_ops_test:is_atom_result(<<5:3>>), \
                   map_ops_test:is_atom_result(self()), \
                   map_ops_test:is_atom_result(make_ref()), \
                   map_ops_test:is_atom_guard(ok), \
                   map_ops_test:is_atom_guard(''), \
                   map_ops_test:is_atom_guard(Utf), \
                   map_ops_test:is_atom_guard(Long), \
                   map_ops_test:is_atom_guard([]), \
                   map_ops_test:is_atom_guard(P59), \
                   map_ops_test:is_atom_guard(Tuple)], \
         ok = file:write_file(\"/dev/stdout\", term_to_binary(Result)), halt().",
        fixture_stem.display(),
    );
    let output = Command::new(erl)
        .args(["-noshell", "-eval"])
        .arg(eval)
        .output()
        .expect("run pinned OTP is_atom oracle");
    assert!(
        output.status.success(),
        "OTP is_atom oracle failed: {}",
        String::from_utf8_lossy(&output.stderr),
    );
    Some(
        erly_etf::decode_with_prefix(&output.stdout)
            .expect("OTP is_atom oracle emits one ETF list"),
    )
}

fn run_is_boolean_pinned_otp() -> Option<EtfTerm> {
    let otp = dreamvm_test_toolchain::OtpInstallation::discover()
        .ok()?
        .root()
        .to_path_buf();
    let erl = otp.join("bin/erl");
    erl.is_file().then_some(())?;
    let fixture = dreamvm_test_fixtures::fixture_path(FIXTURE);
    let fixture_stem = fixture.with_extension("");
    let eval = format!(
        "{{beam_file,inet_db,_,_,_,ShippedFunctions}} = \
             beam_disasm:file(code:which(inet_db)), \
         [ValueInstructions] = \
             [Instructions || {{function,res_check_option,2,_,Instructions}} <- ShippedFunctions], \
         [ok] = [ok || {{bif,is_boolean,{{f,0}},_,_}} <- ValueInstructions], \
         [GuardInstructions] = \
             [Instructions || {{function,crypto_rand_range,1,_,Instructions}} <- ShippedFunctions], \
         [ok] = [ok || {{test,is_boolean,{{f,Fail}},_}} <- GuardInstructions, Fail =/= 0], \
         {{module,map_ops_test}} = code:load_abs(\"{}\"), \
         P59 = 1 bsl 59, P80 = 1 bsl 80, \
         Improper = [head|tail], Tuple = {{tuple,42}}, Map = #{{key=>value}}, \
         Result = [map_ops_test:is_boolean_result(true), \
                   map_ops_test:is_boolean_result(false), \
                   map_ops_test:is_boolean_result(ok), \
                   map_ops_test:is_boolean_result(undefined), \
                   map_ops_test:is_boolean_result('TRUE'), \
                   map_ops_test:is_boolean_result(''), \
                   map_ops_test:is_boolean_result(0), \
                   map_ops_test:is_boolean_result(P59), \
                   map_ops_test:is_boolean_result(P80), \
                   map_ops_test:is_boolean_result(1.5), \
                   map_ops_test:is_boolean_result([]), \
                   map_ops_test:is_boolean_result([item]), \
                   map_ops_test:is_boolean_result(Improper), \
                   map_ops_test:is_boolean_result(Tuple), \
                   map_ops_test:is_boolean_result(Map), \
                   map_ops_test:is_boolean_result(<<1,2,3>>), \
                   map_ops_test:is_boolean_result(<<5:3>>), \
                   map_ops_test:is_boolean_result(self()), \
                   map_ops_test:is_boolean_result(make_ref()), \
                   map_ops_test:is_boolean_guard(true), \
                   map_ops_test:is_boolean_guard(false), \
                   map_ops_test:is_boolean_guard(ok), \
                   map_ops_test:is_boolean_guard('TRUE'), \
                   map_ops_test:is_boolean_guard(Tuple), \
                   map_ops_test:is_boolean_guard(<<5:3>>)], \
         ok = file:write_file(\"/dev/stdout\", term_to_binary(Result)), halt().",
        fixture_stem.display(),
    );
    let output = Command::new(erl)
        .args(["-noshell", "-eval"])
        .arg(eval)
        .output()
        .expect("run pinned OTP is_boolean oracle");
    assert!(
        output.status.success(),
        "OTP is_boolean oracle failed: {}",
        String::from_utf8_lossy(&output.stderr),
    );
    Some(
        erly_etf::decode_with_prefix(&output.stdout)
            .expect("OTP is_boolean oracle emits one ETF list"),
    )
}

fn run_abs_pinned_otp() -> Option<EtfTerm> {
    let otp = dreamvm_test_toolchain::OtpInstallation::discover()
        .ok()?
        .root()
        .to_path_buf();
    let erl = otp.join("bin/erl");
    erl.is_file().then_some(())?;
    let fixture = dreamvm_test_fixtures::fixture_path(FIXTURE);
    let fixture_stem = fixture.with_extension("");
    let eval = format!(
        "{{module,map_ops_test}} = code:load_abs(\"{}\"), \
         P59 = 1 bsl 59, P60 = 1 bsl 60, P63 = 1 bsl 63, P100 = 1 bsl 100, \
         Invalid = {{not_integer,{{nested,42}}}}, \
         Result = [map_ops_test:abs_result(0), \
                   map_ops_test:abs_result(17), \
                   map_ops_test:abs_result(-17), \
                   map_ops_test:abs_result(-P59), \
                   map_ops_test:abs_result(-P60), \
                   map_ops_test:abs_result(-P63), \
                   map_ops_test:abs_result(P100), \
                   map_ops_test:abs_result(-P100), \
                   map_ops_test:abs_result(1.5), \
                   map_ops_test:abs_result(-1.5), \
                   map_ops_test:abs_result(0.0), \
                   map_ops_test:abs_result(-0.0), \
                   map_ops_test:abs_result(Invalid), \
                   map_ops_test:abs_guard(-P100,P100), \
                   map_ops_test:abs_guard(Invalid,0)], \
         ok = file:write_file(\"/dev/stdout\", term_to_binary(Result)), halt().",
        fixture_stem.display(),
    );
    let output = Command::new(erl)
        .args(["-noshell", "-eval"])
        .arg(eval)
        .output()
        .expect("run pinned OTP abs oracle");
    assert!(
        output.status.success(),
        "OTP abs oracle failed: {}",
        String::from_utf8_lossy(&output.stderr),
    );
    Some(erly_etf::decode_with_prefix(&output.stdout).expect("OTP abs oracle emits one ETF list"))
}

fn run_abs_max_pinned_otp() -> Option<EtfTerm> {
    let otp = dreamvm_test_toolchain::OtpInstallation::discover()
        .ok()?
        .root()
        .to_path_buf();
    let erl = otp.join("bin/erl");
    erl.is_file().then_some(())?;
    let fixture = dreamvm_test_fixtures::fixture_path(FIXTURE);
    let fixture_stem = fixture.with_extension("");
    let eval = format!(
        "{{module,map_ops_test}} = code:load_abs(\"{}\"), \
         Max = erlang:system_info(max_integer), \
         Result = [map_ops_test:abs_result(Max), map_ops_test:abs_result(-Max)], \
         ok = file:write_file(\"/dev/stdout\", term_to_binary(Result)), halt().",
        fixture_stem.display(),
    );
    let output = Command::new(erl)
        .args(["-noshell", "-eval"])
        .arg(eval)
        .output()
        .expect("run pinned OTP maximum-width abs oracle");
    assert!(
        output.status.success(),
        "OTP maximum-width abs oracle failed: {}",
        String::from_utf8_lossy(&output.stderr),
    );
    Some(
        erly_etf::decode_with_prefix(&output.stdout)
            .expect("OTP maximum-width abs oracle emits one ETF list"),
    )
}

fn run_float_pinned_otp() -> Option<EtfTerm> {
    let otp = dreamvm_test_toolchain::OtpInstallation::discover()
        .ok()?
        .root()
        .to_path_buf();
    let erl = otp.join("bin/erl");
    erl.is_file().then_some(())?;
    let fixture = dreamvm_test_fixtures::fixture_path(FIXTURE);
    let fixture_stem = fixture.with_extension("");
    let eval = format!(
        "{{beam_file,eval_bits,_,_,_,EvalFunctions}} = \
             beam_disasm:file(code:which(eval_bits)), \
         [EvalInstructions] = \
             [Instructions || {{function,coerce_to_float,2,_,Instructions}} \
                              <- EvalFunctions], \
         [ok] = [ok || {{gc_bif,float,{{f,0}},2,[{{x,1}}],{{x,0}}}} \
                           <- EvalInstructions], \
         {{beam_file,qlc_pt,_,_,_,GuardFunctions}} = \
             beam_disasm:file(code:which(qlc_pt)), \
         [GuardInstructions] = \
             [Instructions || {{function,has_int,1,_,Instructions}} \
                              <- GuardFunctions], \
         [ok] = [ok || {{gc_bif,float,{{f,Fail}},3,[{{x,2}}],{{x,1}}}} \
                           <- GuardInstructions, Fail =/= 0], \
         {{module,map_ops_test}} = code:load_abs(\"{}\"), \
         P53 = 1 bsl 53, P59 = 1 bsl 59, P63 = 1 bsl 63, \
         P116 = 1 bsl 116, P1023 = 1 bsl 1023, P1024 = 1 bsl 1024, \
         MaxFiniteInteger = ((1 bsl 53) - 1) bsl 971, \
         Limb = P116 + P63 + 1, Invalid = {{not_integer,{{nested,42}}}}, \
         Result = [map_ops_test:float_result(0.0), \
                   map_ops_test:float_result(-0.0), \
                   map_ops_test:float_result(1.5), \
                   map_ops_test:float_result(-1.5), \
                   map_ops_test:float_result(1.7976931348623157e308), \
                   map_ops_test:float_result(-1.7976931348623157e308), \
                   map_ops_test:float_result(0), \
                   map_ops_test:float_result(17), \
                   map_ops_test:float_result(-17), \
                   map_ops_test:float_result(P59), \
                   map_ops_test:float_result(-P59), \
                   map_ops_test:float_result(P53 - 1), \
                   map_ops_test:float_result(P53), \
                   map_ops_test:float_result(P53 + 1), \
                   map_ops_test:float_result(-(P53 + 1)), \
                   map_ops_test:float_result(Limb), \
                   map_ops_test:float_result(-Limb), \
                   map_ops_test:float_result(P1023), \
                   map_ops_test:float_result(-P1023), \
                   map_ops_test:float_result(MaxFiniteInteger), \
                   map_ops_test:float_result(-MaxFiniteInteger), \
                   map_ops_test:float_result(P1024), \
                   map_ops_test:float_result(-P1024), \
                   map_ops_test:float_result(not_number), \
                   map_ops_test:float_result(Invalid), \
                   map_ops_test:float_guard(Limb,float(P116)), \
                   map_ops_test:float_guard(-0.0,-0.0), \
                   map_ops_test:float_guard(P1024,0.0), \
                   map_ops_test:float_guard(Invalid,0.0)], \
         ok = file:write_file(\"/dev/stdout\", term_to_binary(Result)), halt().",
        fixture_stem.display(),
    );
    let output = Command::new(erl)
        .args(["-noshell", "-eval"])
        .arg(eval)
        .output()
        .expect("run pinned OTP float oracle");
    assert!(
        output.status.success(),
        "OTP float oracle failed: {}",
        String::from_utf8_lossy(&output.stderr),
    );
    Some(erly_etf::decode_with_prefix(&output.stdout).expect("OTP float oracle emits one ETF list"))
}

fn run_floor_pinned_otp() -> Option<EtfTerm> {
    let otp = dreamvm_test_toolchain::OtpInstallation::discover()
        .ok()?
        .root()
        .to_path_buf();
    let erl = otp.join("bin/erl");
    erl.is_file().then_some(())?;
    let fixture = dreamvm_test_fixtures::fixture_path(FIXTURE);
    let fixture_stem = fixture.with_extension("");
    let eval = format!(
        "{{beam_file,inet_dns,_,_,_,ShippedFunctions}} = \
             beam_disasm:file(code:which(inet_dns)), \
         [ShippedInstructions] = \
             [Instructions || {{function,encode_loc_size,1,_,Instructions}} \
                              <- ShippedFunctions], \
         [ok] = [ok || {{gc_bif,floor,{{f,0}},1,_,_}} <- ShippedInstructions], \
         {{module,map_ops_test}} = code:load_abs(\"{}\"), \
         P59 = 1 bsl 59, P100 = 1 bsl 100, \
         Invalid = {{not_integer,{{nested,42}}}}, \
         Result = [map_ops_test:floor_result(0), \
                   map_ops_test:floor_result(17), \
                   map_ops_test:floor_result(-17), \
                   map_ops_test:floor_result(P59), \
                   map_ops_test:floor_result(-P59), \
                   map_ops_test:floor_result(P100), \
                   map_ops_test:floor_result(-P100), \
                   map_ops_test:floor_result(0.0), \
                   map_ops_test:floor_result(-0.0), \
                   map_ops_test:floor_result(0.5), \
                   map_ops_test:floor_result(-0.5), \
                   map_ops_test:floor_result(1.5), \
                   map_ops_test:floor_result(-1.5), \
                   map_ops_test:floor_result(-0.49999999999999994), \
                   map_ops_test:floor_result(-0.5000000000000001), \
                   map_ops_test:floor_result(-0.9999999999999999), \
                   map_ops_test:floor_result(-1.0000000000000002), \
                   map_ops_test:floor_result(9223372036854775808.0), \
                   map_ops_test:floor_result(-9223372036854775808.0), \
                   map_ops_test:floor_result(1.0e30), \
                   map_ops_test:floor_result(-1.0e30), \
                   map_ops_test:floor_result(1.7976931348623157e308), \
                   map_ops_test:floor_result(-1.7976931348623157e308), \
                   map_ops_test:floor_result(Invalid), \
                   map_ops_test:floor_guard(-1.5,-2), \
                   map_ops_test:floor_guard(P100,P100), \
                   map_ops_test:floor_guard(-0.5000000000000001,-1), \
                   map_ops_test:floor_guard(1.5,2), \
                   map_ops_test:floor_guard(Invalid,0)], \
         ok = file:write_file(\"/dev/stdout\", term_to_binary(Result)), halt().",
        fixture_stem.display(),
    );
    let output = Command::new(erl)
        .args(["-noshell", "-eval"])
        .arg(eval)
        .output()
        .expect("run pinned OTP floor oracle");
    assert!(
        output.status.success(),
        "OTP floor oracle failed: {}",
        String::from_utf8_lossy(&output.stderr),
    );
    Some(erly_etf::decode_with_prefix(&output.stdout).expect("OTP floor oracle emits one ETF list"))
}

fn run_floor_max_pinned_otp() -> Option<EtfTerm> {
    let otp = dreamvm_test_toolchain::OtpInstallation::discover()
        .ok()?
        .root()
        .to_path_buf();
    let erl = otp.join("bin/erl");
    erl.is_file().then_some(())?;
    let fixture = dreamvm_test_fixtures::fixture_path(FIXTURE);
    let fixture_stem = fixture.with_extension("");
    let eval = format!(
        "{{module,map_ops_test}} = code:load_abs(\"{}\"), \
         Max = erlang:system_info(max_integer), \
         Result = [map_ops_test:floor_result(Max), map_ops_test:floor_result(-Max)], \
         ok = file:write_file(\"/dev/stdout\", term_to_binary(Result)), halt().",
        fixture_stem.display(),
    );
    let output = Command::new(erl)
        .args(["-noshell", "-eval"])
        .arg(eval)
        .output()
        .expect("run pinned OTP maximum-width floor oracle");
    assert!(
        output.status.success(),
        "OTP maximum-width floor oracle failed: {}",
        String::from_utf8_lossy(&output.stderr),
    );
    Some(
        erly_etf::decode_with_prefix(&output.stdout)
            .expect("OTP maximum-width floor oracle emits one ETF list"),
    )
}

fn run_trunc_pinned_otp() -> Option<EtfTerm> {
    let otp = dreamvm_test_toolchain::OtpInstallation::discover()
        .ok()?
        .root()
        .to_path_buf();
    let erl = otp.join("bin/erl");
    erl.is_file().then_some(())?;
    let fixture = dreamvm_test_fixtures::fixture_path(FIXTURE);
    let fixture_stem = fixture.with_extension("");
    let eval = format!(
        "{{beam_file,beam_lib,_,_,_,ShippedFunctions}} = \
             beam_disasm:file(code:which(beam_lib)), \
         [ShippedInstructions] = \
             [Instructions || {{function,scan_beam,5,_,Instructions}} \
                              <- ShippedFunctions], \
         [ok] = [ok || {{gc_bif,trunc,{{f,0}},_,_,_}} <- ShippedInstructions], \
         {{module,map_ops_test}} = code:load_abs(\"{}\"), \
         P59 = 1 bsl 59, P100 = 1 bsl 100, \
         Invalid = {{not_integer,{{nested,42}}}}, \
         Result = [map_ops_test:trunc_result(0), \
                   map_ops_test:trunc_result(17), \
                   map_ops_test:trunc_result(-17), \
                   map_ops_test:trunc_result(P59), \
                   map_ops_test:trunc_result(-P59), \
                   map_ops_test:trunc_result(P100), \
                   map_ops_test:trunc_result(-P100), \
                   map_ops_test:trunc_result(0.0), \
                   map_ops_test:trunc_result(-0.0), \
                   map_ops_test:trunc_result(0.5), \
                   map_ops_test:trunc_result(-0.5), \
                   map_ops_test:trunc_result(1.5), \
                   map_ops_test:trunc_result(-1.5), \
                   map_ops_test:trunc_result(0.9999999999999999), \
                   map_ops_test:trunc_result(1.0000000000000002), \
                   map_ops_test:trunc_result(-0.9999999999999999), \
                   map_ops_test:trunc_result(-1.0000000000000002), \
                   map_ops_test:trunc_result(9223372036854775808.0), \
                   map_ops_test:trunc_result(-9223372036854775808.0), \
                   map_ops_test:trunc_result(1.0e30), \
                   map_ops_test:trunc_result(-1.0e30), \
                   map_ops_test:trunc_result(1.7976931348623157e308), \
                   map_ops_test:trunc_result(-1.7976931348623157e308), \
                   map_ops_test:trunc_result(Invalid), \
                   map_ops_test:trunc_guard(-1.5,-1), \
                   map_ops_test:trunc_guard(P100,P100), \
                   map_ops_test:trunc_guard(0.9999999999999999,0), \
                   map_ops_test:trunc_guard(-1.5,-2), \
                   map_ops_test:trunc_guard(Invalid,0)], \
         ok = file:write_file(\"/dev/stdout\", term_to_binary(Result)), halt().",
        fixture_stem.display(),
    );
    let output = Command::new(erl)
        .args(["-noshell", "-eval"])
        .arg(eval)
        .output()
        .expect("run pinned OTP trunc oracle");
    assert!(
        output.status.success(),
        "OTP trunc oracle failed: {}",
        String::from_utf8_lossy(&output.stderr),
    );
    Some(erly_etf::decode_with_prefix(&output.stdout).expect("OTP trunc oracle emits one ETF list"))
}

fn run_trunc_max_pinned_otp() -> Option<EtfTerm> {
    let otp = dreamvm_test_toolchain::OtpInstallation::discover()
        .ok()?
        .root()
        .to_path_buf();
    let erl = otp.join("bin/erl");
    erl.is_file().then_some(())?;
    let fixture = dreamvm_test_fixtures::fixture_path(FIXTURE);
    let fixture_stem = fixture.with_extension("");
    let eval = format!(
        "{{module,map_ops_test}} = code:load_abs(\"{}\"), \
         Max = erlang:system_info(max_integer), \
         Result = [map_ops_test:trunc_result(Max), map_ops_test:trunc_result(-Max)], \
         ok = file:write_file(\"/dev/stdout\", term_to_binary(Result)), halt().",
        fixture_stem.display(),
    );
    let output = Command::new(erl)
        .args(["-noshell", "-eval"])
        .arg(eval)
        .output()
        .expect("run pinned OTP maximum-width trunc oracle");
    assert!(
        output.status.success(),
        "OTP maximum-width trunc oracle failed: {}",
        String::from_utf8_lossy(&output.stderr),
    );
    Some(
        erly_etf::decode_with_prefix(&output.stdout)
            .expect("OTP maximum-width trunc oracle emits one ETF list"),
    )
}

fn run_round_pinned_otp() -> Option<EtfTerm> {
    let otp = dreamvm_test_toolchain::OtpInstallation::discover()
        .ok()?
        .root()
        .to_path_buf();
    let erl = otp.join("bin/erl");
    erl.is_file().then_some(())?;
    let fixture = dreamvm_test_fixtures::fixture_path(FIXTURE);
    let fixture_stem = fixture.with_extension("");
    let eval = format!(
        "{{module,map_ops_test}} = code:load_abs(\"{}\"), \
         P59 = 1 bsl 59, P100 = 1 bsl 100, \
         Invalid = {{not_integer,{{nested,42}}}}, \
         Result = [map_ops_test:round_result(0), \
                   map_ops_test:round_result(17), \
                   map_ops_test:round_result(-17), \
                   map_ops_test:round_result(P59), \
                   map_ops_test:round_result(-P59), \
                   map_ops_test:round_result(P100), \
                   map_ops_test:round_result(-P100), \
                   map_ops_test:round_result(-0.0), \
                   map_ops_test:round_result(0.5), \
                   map_ops_test:round_result(-0.5), \
                   map_ops_test:round_result(1.5), \
                   map_ops_test:round_result(-1.5), \
                   map_ops_test:round_result(0.49999999999999994), \
                   map_ops_test:round_result(0.5000000000000001), \
                   map_ops_test:round_result(-0.49999999999999994), \
                   map_ops_test:round_result(-0.5000000000000001), \
                   map_ops_test:round_result(9223372036854775808.0), \
                   map_ops_test:round_result(-9223372036854775808.0), \
                   map_ops_test:round_result(1.0e30), \
                   map_ops_test:round_result(1.7976931348623157e308), \
                   map_ops_test:round_result(Invalid), \
                   map_ops_test:round_guard(-1.5,-2), \
                   map_ops_test:round_guard(P100,P100), \
                   map_ops_test:round_guard(Invalid,0)], \
         ok = file:write_file(\"/dev/stdout\", term_to_binary(Result)), halt().",
        fixture_stem.display(),
    );
    let output = Command::new(erl)
        .args(["-noshell", "-eval"])
        .arg(eval)
        .output()
        .expect("run pinned OTP round oracle");
    assert!(
        output.status.success(),
        "OTP round oracle failed: {}",
        String::from_utf8_lossy(&output.stderr),
    );
    Some(erly_etf::decode_with_prefix(&output.stdout).expect("OTP round oracle emits one ETF list"))
}

fn run_round_max_pinned_otp() -> Option<EtfTerm> {
    let otp = dreamvm_test_toolchain::OtpInstallation::discover()
        .ok()?
        .root()
        .to_path_buf();
    let erl = otp.join("bin/erl");
    erl.is_file().then_some(())?;
    let fixture = dreamvm_test_fixtures::fixture_path(FIXTURE);
    let fixture_stem = fixture.with_extension("");
    let eval = format!(
        "{{module,map_ops_test}} = code:load_abs(\"{}\"), \
         Max = erlang:system_info(max_integer), \
         Result = [map_ops_test:round_result(Max), map_ops_test:round_result(-Max)], \
         ok = file:write_file(\"/dev/stdout\", term_to_binary(Result)), halt().",
        fixture_stem.display(),
    );
    let output = Command::new(erl)
        .args(["-noshell", "-eval"])
        .arg(eval)
        .output()
        .expect("run pinned OTP maximum-width round oracle");
    assert!(
        output.status.success(),
        "OTP maximum-width round oracle failed: {}",
        String::from_utf8_lossy(&output.stderr),
    );
    Some(
        erly_etf::decode_with_prefix(&output.stdout)
            .expect("OTP maximum-width round oracle emits one ETF list"),
    )
}

fn run_neg_pinned_otp() -> Option<EtfTerm> {
    let otp = dreamvm_test_toolchain::OtpInstallation::discover()
        .ok()?
        .root()
        .to_path_buf();
    let erl = otp.join("bin/erl");
    erl.is_file().then_some(())?;
    let fixture = dreamvm_test_fixtures::fixture_path(FIXTURE);
    let fixture_stem = fixture.with_extension("");
    let eval = format!(
        "{{module,map_ops_test}} = code:load_abs(\"{}\"), \
         P59 = 1 bsl 59, P60 = 1 bsl 60, P63 = 1 bsl 63, P100 = 1 bsl 100, \
         Invalid = {{not_integer,{{nested,42}}}}, \
         Result = [map_ops_test:neg_result(0), \
                   map_ops_test:neg_result(17), \
                   map_ops_test:neg_result(-17), \
                   map_ops_test:neg_result(P59), \
                   map_ops_test:neg_result(-P59), \
                   map_ops_test:neg_result(P60), \
                   map_ops_test:neg_result(-P60), \
                   map_ops_test:neg_result(P63), \
                   map_ops_test:neg_result(-P63), \
                   map_ops_test:neg_result(P100), \
                   map_ops_test:neg_result(-P100), \
                   map_ops_test:neg_result(1.5), \
                   map_ops_test:neg_result(-1.5), \
                   map_ops_test:neg_result(0.0), \
                   map_ops_test:neg_result(-0.0), \
                   map_ops_test:neg_result(Invalid), \
                   map_ops_test:neg_guard(-P100,P100), \
                   map_ops_test:neg_guard(Invalid,0)], \
         ok = file:write_file(\"/dev/stdout\", term_to_binary(Result)), halt().",
        fixture_stem.display(),
    );
    let output = Command::new(erl)
        .args(["-noshell", "-eval"])
        .arg(eval)
        .output()
        .expect("run pinned OTP unary minus oracle");
    assert!(
        output.status.success(),
        "OTP unary minus oracle failed: {}",
        String::from_utf8_lossy(&output.stderr),
    );
    Some(
        erly_etf::decode_with_prefix(&output.stdout)
            .expect("OTP unary minus oracle emits one ETF list"),
    )
}

fn run_neg_max_pinned_otp() -> Option<EtfTerm> {
    let otp = dreamvm_test_toolchain::OtpInstallation::discover()
        .ok()?
        .root()
        .to_path_buf();
    let erl = otp.join("bin/erl");
    erl.is_file().then_some(())?;
    let fixture = dreamvm_test_fixtures::fixture_path(FIXTURE);
    let fixture_stem = fixture.with_extension("");
    let eval = format!(
        "{{module,map_ops_test}} = code:load_abs(\"{}\"), \
         Max = erlang:system_info(max_integer), \
         Result = [map_ops_test:neg_result(Max), map_ops_test:neg_result(-Max)], \
         ok = file:write_file(\"/dev/stdout\", term_to_binary(Result)), halt().",
        fixture_stem.display(),
    );
    let output = Command::new(erl)
        .args(["-noshell", "-eval"])
        .arg(eval)
        .output()
        .expect("run pinned OTP maximum-width unary minus oracle");
    assert!(
        output.status.success(),
        "OTP maximum-width unary minus oracle failed: {}",
        String::from_utf8_lossy(&output.stderr),
    );
    Some(
        erly_etf::decode_with_prefix(&output.stdout)
            .expect("OTP maximum-width unary minus oracle emits one ETF list"),
    )
}

fn run_bnot_pinned_otp() -> Option<EtfTerm> {
    let otp = dreamvm_test_toolchain::OtpInstallation::discover()
        .ok()?
        .root()
        .to_path_buf();
    let erl = otp.join("bin/erl");
    erl.is_file().then_some(())?;
    let fixture = dreamvm_test_fixtures::fixture_path(FIXTURE);
    let fixture_stem = fixture.with_extension("");
    let eval = format!(
        "{{module,map_ops_test}} = code:load_abs(\"{}\"), \
         P59 = 1 bsl 59, P60 = 1 bsl 60, P63 = 1 bsl 63, P100 = 1 bsl 100, \
         Invalid = {{not_integer,{{nested,42}}}}, \
         Result = [map_ops_test:bnot_result(0), \
                   map_ops_test:bnot_result(-1), \
                   map_ops_test:bnot_result(17), \
                   map_ops_test:bnot_result(-17), \
                   map_ops_test:bnot_result(P59-1), \
                   map_ops_test:bnot_result(-P59), \
                   map_ops_test:bnot_result(P60), \
                   map_ops_test:bnot_result(-P60), \
                   map_ops_test:bnot_result(P63), \
                   map_ops_test:bnot_result(-P63), \
                   map_ops_test:bnot_result(P100), \
                   map_ops_test:bnot_result(-P100), \
                   map_ops_test:bnot_result(Invalid), \
                   map_ops_test:bnot_result(1.0), \
                   map_ops_test:bnot_guard(-P100,P100-1), \
                   map_ops_test:bnot_guard(Invalid,0)], \
         ok = file:write_file(\"/dev/stdout\", term_to_binary(Result)), halt().",
        fixture_stem.display(),
    );
    let output = Command::new(erl)
        .args(["-noshell", "-eval"])
        .arg(eval)
        .output()
        .expect("run pinned OTP bnot oracle");
    assert!(
        output.status.success(),
        "OTP bnot oracle failed: {}",
        String::from_utf8_lossy(&output.stderr),
    );
    Some(erly_etf::decode_with_prefix(&output.stdout).expect("OTP bnot oracle emits one ETF list"))
}

fn run_bnot_max_pinned_otp() -> Option<EtfTerm> {
    let otp = dreamvm_test_toolchain::OtpInstallation::discover()
        .ok()?
        .root()
        .to_path_buf();
    let erl = otp.join("bin/erl");
    erl.is_file().then_some(())?;
    let fixture = dreamvm_test_fixtures::fixture_path(FIXTURE);
    let fixture_stem = fixture.with_extension("");
    let eval = format!(
        "{{module,map_ops_test}} = code:load_abs(\"{}\"), \
         Max = erlang:system_info(max_integer), \
         Result = [map_ops_test:bnot_max_result(Max), \
                   map_ops_test:bnot_max_result(-Max), \
                   map_ops_test:bnot_guard(Max,0)], \
         ok = file:write_file(\"/dev/stdout\", term_to_binary(Result)), halt().",
        fixture_stem.display(),
    );
    let output = Command::new(erl)
        .args(["-noshell", "-eval"])
        .arg(eval)
        .output()
        .expect("run pinned OTP maximum-width bnot oracle");
    assert!(
        output.status.success(),
        "OTP maximum-width bnot oracle failed: {}",
        String::from_utf8_lossy(&output.stderr),
    );
    Some(
        erly_etf::decode_with_prefix(&output.stdout)
            .expect("OTP maximum-width bnot oracle emits one ETF list"),
    )
}

fn run_band_pinned_otp() -> Option<EtfTerm> {
    let otp = dreamvm_test_toolchain::OtpInstallation::discover()
        .ok()?
        .root()
        .to_path_buf();
    let erl = otp.join("bin/erl");
    erl.is_file().then_some(())?;
    let fixture = dreamvm_test_fixtures::fixture_path(FIXTURE);
    let fixture_stem = fixture.with_extension("");
    let eval = format!(
        "{{module,map_ops_test}} = code:load_abs(\"{}\"), \
         P59 = 1 bsl 59, P100 = 1 bsl 100, P200 = 1 bsl 200, \
         Invalid = {{not_integer,{{nested,42}}}}, \
         Result = [map_ops_test:band_result(12,10), \
                   map_ops_test:band_result(-7,-3), \
                   map_ops_test:band_result(P59,-1), \
                   map_ops_test:band_result(-P100,P100+255), \
                   map_ops_test:band_result(-P100,-(1 bsl 50)), \
                   map_ops_test:band_result(P100+255,255), \
                   map_ops_test:band_result(P200,-2), \
                   map_ops_test:band_result(Invalid,7), \
                   map_ops_test:band_result(7,Invalid), \
                   map_ops_test:band_result(1.0,7), \
                   map_ops_test:band_guard(-P100,P100+255,P100), \
                   map_ops_test:band_guard(Invalid,7,0)], \
         ok = file:write_file(\"/dev/stdout\", term_to_binary(Result)), halt().",
        fixture_stem.display(),
    );
    let output = Command::new(erl)
        .args(["-noshell", "-eval"])
        .arg(eval)
        .output()
        .expect("run pinned OTP band oracle");
    assert!(
        output.status.success(),
        "OTP band oracle failed: {}",
        String::from_utf8_lossy(&output.stderr),
    );
    Some(erly_etf::decode_with_prefix(&output.stdout).expect("OTP band oracle emits one ETF list"))
}

fn run_bor_pinned_otp() -> Option<EtfTerm> {
    let otp = dreamvm_test_toolchain::OtpInstallation::discover()
        .ok()?
        .root()
        .to_path_buf();
    let erl = otp.join("bin/erl");
    erl.is_file().then_some(())?;
    let fixture = dreamvm_test_fixtures::fixture_path(FIXTURE);
    let fixture_stem = fixture.with_extension("");
    let eval = format!(
        "{{module,map_ops_test}} = code:load_abs(\"{}\"), \
         P59 = 1 bsl 59, P60 = 1 bsl 60, P100 = 1 bsl 100, \
         Invalid = {{not_integer,{{nested,42}}}}, \
         Result = [map_ops_test:bor_result(12,10), \
                   map_ops_test:bor_result(-7,-3), \
                   map_ops_test:bor_result(P59,3), \
                   map_ops_test:bor_result(3,P60), \
                   map_ops_test:bor_result(P100,255), \
                   map_ops_test:bor_result(P100,-P100), \
                   map_ops_test:bor_result(-P100,-(1 bsl 50)), \
                   map_ops_test:bor_result(P100,-1), \
                   map_ops_test:bor_result(Invalid,7), \
                   map_ops_test:bor_result(7,Invalid), \
                   map_ops_test:bor_result(1.0,7), \
                   map_ops_test:bor_result(7,1.0), \
                   map_ops_test:bor_guard(P100,255,P100+255), \
                   map_ops_test:bor_guard(Invalid,7,0)], \
         ok = file:write_file(\"/dev/stdout\", term_to_binary(Result)), halt().",
        fixture_stem.display(),
    );
    let output = Command::new(erl)
        .args(["-noshell", "-eval"])
        .arg(eval)
        .output()
        .expect("run pinned OTP bor oracle");
    assert!(
        output.status.success(),
        "OTP bor oracle failed: {}",
        String::from_utf8_lossy(&output.stderr),
    );
    Some(erly_etf::decode_with_prefix(&output.stdout).expect("OTP bor oracle emits one ETF list"))
}

fn run_bor_max_pinned_otp() -> Option<EtfTerm> {
    let otp = dreamvm_test_toolchain::OtpInstallation::discover()
        .ok()?
        .root()
        .to_path_buf();
    let erl = otp.join("bin/erl");
    erl.is_file().then_some(())?;
    let fixture = dreamvm_test_fixtures::fixture_path(FIXTURE);
    let fixture_stem = fixture.with_extension("");
    let eval = format!(
        "{{module,map_ops_test}} = code:load_abs(\"{}\"), \
         Max = erlang:system_info(max_integer), \
         Result = [map_ops_test:bor_result(Max,0), \
                   map_ops_test:bor_result(-Max,0), \
                   map_ops_test:bor_result(Max,-1)], \
         ok = file:write_file(\"/dev/stdout\", term_to_binary(Result)), halt().",
        fixture_stem.display(),
    );
    let output = Command::new(erl)
        .args(["-noshell", "-eval"])
        .arg(eval)
        .output()
        .expect("run pinned OTP maximum-width bor oracle");
    assert!(
        output.status.success(),
        "OTP maximum-width bor oracle failed: {}",
        String::from_utf8_lossy(&output.stderr),
    );
    Some(
        erly_etf::decode_with_prefix(&output.stdout)
            .expect("OTP maximum-width bor oracle emits one ETF list"),
    )
}

fn run_bsl_pinned_otp() -> Option<EtfTerm> {
    let otp = dreamvm_test_toolchain::OtpInstallation::discover()
        .ok()?
        .root()
        .to_path_buf();
    let erl = otp.join("bin/erl");
    erl.is_file().then_some(())?;
    let fixture = dreamvm_test_fixtures::fixture_path(FIXTURE);
    let fixture_stem = fixture.with_extension("");
    let eval = format!(
        "{{module,map_ops_test}} = code:load_abs(\"{}\"), \
         P100 = 1 bsl 100, Huge = 1 bsl 100, \
         OtpBoxed = 1 bsl 59, OtpBoxedNegative = -OtpBoxed - 1, \
         Invalid = {{not_integer,{{nested,42}}}}, \
         Result = [map_ops_test:bsl_result(1,8), \
                   map_ops_test:bsl_result(-1,8), \
                   map_ops_test:bsl_result(256,-4), \
                   map_ops_test:bsl_result(-256,-4), \
                   map_ops_test:bsl_result(1,59), \
                   map_ops_test:bsl_result(1,60), \
                   map_ops_test:bsl_result(P100,50), \
                   map_ops_test:bsl_result(P100,-50), \
                   map_ops_test:bsl_result(-P100,-50), \
                   map_ops_test:bsl_result(1,-100), \
                   map_ops_test:bsl_result(-1,-100), \
                   map_ops_test:bsl_result(0,Huge), \
                   map_ops_test:bsl_result(1,-Huge), \
                   map_ops_test:bsl_result(-1,-Huge), \
                   map_ops_test:bsl_result(0,OtpBoxed), \
                   map_ops_test:bsl_result(1,OtpBoxedNegative), \
                   map_ops_test:bsl_result(-1,OtpBoxedNegative), \
                   map_ops_test:bsl_result(1,OtpBoxed), \
                   map_ops_test:bsl_result(1,Huge), \
                   map_ops_test:bsl_result(Invalid,Huge), \
                   map_ops_test:bsl_result(Invalid,7), \
                   map_ops_test:bsl_result(7,Invalid), \
                   map_ops_test:bsl_result(1.0,7), \
                   map_ops_test:bsl_result(7,1.0), \
                   map_ops_test:bsl_guard(-P100,-50,-(1 bsl 50)), \
                   map_ops_test:bsl_guard(Invalid,7,0), \
                   map_ops_test:bsl_guard(1,{},0)], \
         ok = file:write_file(\"/dev/stdout\", term_to_binary(Result)), halt().",
        fixture_stem.display(),
        OTP_MAX_BIGNUM_BITS,
    );
    let output = Command::new(erl)
        .args(["-noshell", "-eval"])
        .arg(eval)
        .output()
        .expect("run pinned OTP bsl oracle");
    assert!(
        output.status.success(),
        "OTP bsl oracle failed: {}",
        String::from_utf8_lossy(&output.stderr),
    );
    Some(erly_etf::decode_with_prefix(&output.stdout).expect("OTP bsl oracle emits one ETF list"))
}

fn run_bsl_width_limit_pinned_otp() -> Option<EtfTerm> {
    let otp = dreamvm_test_toolchain::OtpInstallation::discover()
        .ok()?
        .root()
        .to_path_buf();
    let erl = otp.join("bin/erl");
    erl.is_file().then_some(())?;
    let fixture = dreamvm_test_fixtures::fixture_path(FIXTURE);
    let fixture_stem = fixture.with_extension("");
    let eval = format!(
        "{{module,map_ops_test}} = code:load_abs(\"{}\"), \
         Max = erlang:system_info(max_integer), \
         Result = [map_ops_test:bsl_max_result(1,{}), \
                   map_ops_test:bsl_max_result(Max,1), \
                   map_ops_test:bsl_max_result(3,{})], \
         ok = file:write_file(\"/dev/stdout\", term_to_binary(Result)), halt().",
        fixture_stem.display(),
        OTP_MAX_BIGNUM_BITS,
        OTP_MAX_BIGNUM_BITS - 1,
    );
    let output = Command::new(erl)
        .args(["-noshell", "-eval"])
        .arg(eval)
        .output()
        .expect("run pinned OTP bsl width-limit oracle");
    assert!(
        output.status.success(),
        "OTP bsl width-limit oracle failed: {}",
        String::from_utf8_lossy(&output.stderr),
    );
    Some(
        erly_etf::decode_with_prefix(&output.stdout)
            .expect("OTP bsl width-limit oracle emits one ETF list"),
    )
}

fn run_bsl_max_pinned_otp() -> Option<EtfTerm> {
    let otp = dreamvm_test_toolchain::OtpInstallation::discover()
        .ok()?
        .root()
        .to_path_buf();
    let erl = otp.join("bin/erl");
    erl.is_file().then_some(())?;
    let fixture = dreamvm_test_fixtures::fixture_path(FIXTURE);
    let fixture_stem = fixture.with_extension("");
    let eval = format!(
        "{{module,map_ops_test}} = code:load_abs(\"{}\"), \
         Max = erlang:system_info(max_integer), \
         Result = [map_ops_test:bsl_result(1,{}), \
                   map_ops_test:bsl_result(Max,0), \
                   map_ops_test:bsl_result(-1,{}), \
                   map_ops_test:bsl_max_result(-1,{}), \
                   map_ops_test:bsl_guard(1,{},0)], \
         ok = file:write_file(\"/dev/stdout\", term_to_binary(Result)), halt().",
        fixture_stem.display(),
        OTP_MAX_BIGNUM_BITS - 1,
        OTP_MAX_BIGNUM_BITS - 1,
        OTP_MAX_BIGNUM_BITS,
        OTP_MAX_BIGNUM_BITS,
    );
    let output = Command::new(erl)
        .args(["-noshell", "-eval"])
        .arg(eval)
        .output()
        .expect("run pinned OTP maximum-width bsl oracle");
    assert!(
        output.status.success(),
        "OTP maximum-width bsl oracle failed: {}",
        String::from_utf8_lossy(&output.stderr),
    );
    Some(
        erly_etf::decode_with_prefix(&output.stdout)
            .expect("OTP maximum-width bsl oracle emits one ETF list"),
    )
}

fn run_bsr_pinned_otp() -> Option<EtfTerm> {
    let otp = dreamvm_test_toolchain::OtpInstallation::discover()
        .ok()?
        .root()
        .to_path_buf();
    let erl = otp.join("bin/erl");
    erl.is_file().then_some(())?;
    let fixture = dreamvm_test_fixtures::fixture_path(FIXTURE);
    let fixture_stem = fixture.with_extension("");
    let eval = format!(
        "{{module,map_ops_test}} = code:load_abs(\"{}\"), \
         P100 = 1 bsl 100, Huge = 1 bsl 100, \
         OtpBoxed = 1 bsl 59, OtpBoxedNegative = -OtpBoxed - 1, \
         Invalid = {{not_integer,{{nested,42}}}}, \
         Result = [map_ops_test:bsr_result(256,4), \
                   map_ops_test:bsr_result(-256,4), \
                   map_ops_test:bsr_result(1,-8), \
                   map_ops_test:bsr_result(-1,-8), \
                   map_ops_test:bsr_result(P100,50), \
                   map_ops_test:bsr_result(-P100,50), \
                   map_ops_test:bsr_result(P100,-50), \
                   map_ops_test:bsr_result(-P100,-50), \
                   map_ops_test:bsr_result(1,100), \
                   map_ops_test:bsr_result(-1,100), \
                   map_ops_test:bsr_result(0,Huge), \
                   map_ops_test:bsr_result(1,Huge), \
                   map_ops_test:bsr_result(-1,Huge), \
                   map_ops_test:bsr_result(0,-Huge), \
                   map_ops_test:bsr_result(0,OtpBoxed), \
                   map_ops_test:bsr_result(1,OtpBoxed), \
                   map_ops_test:bsr_result(-1,OtpBoxed), \
                   map_ops_test:bsr_result(0,OtpBoxedNegative), \
                   map_ops_test:bsr_result(1,OtpBoxedNegative), \
                   map_ops_test:bsr_result(1,-Huge), \
                   map_ops_test:bsr_result(Invalid,OtpBoxedNegative), \
                   map_ops_test:bsr_result(7,Invalid), \
                   map_ops_test:bsr_result(1.0,7), \
                   map_ops_test:bsr_result(7,1.0), \
                   map_ops_test:bsr_guard(-P100,50,-(1 bsl 50)), \
                   map_ops_test:bsr_guard(Invalid,7,0), \
                   map_ops_test:bsr_guard(1,-Huge,0)], \
         ok = file:write_file(\"/dev/stdout\", term_to_binary(Result)), halt().",
        fixture_stem.display(),
    );
    let output = Command::new(erl)
        .args(["-noshell", "-eval"])
        .arg(eval)
        .output()
        .expect("run pinned OTP bsr oracle");
    assert!(
        output.status.success(),
        "OTP bsr oracle failed: {}",
        String::from_utf8_lossy(&output.stderr),
    );
    Some(erly_etf::decode_with_prefix(&output.stdout).expect("OTP bsr oracle emits one ETF list"))
}

fn run_bsr_max_pinned_otp() -> Option<EtfTerm> {
    let otp = dreamvm_test_toolchain::OtpInstallation::discover()
        .ok()?
        .root()
        .to_path_buf();
    let erl = otp.join("bin/erl");
    erl.is_file().then_some(())?;
    let fixture = dreamvm_test_fixtures::fixture_path(FIXTURE);
    let fixture_stem = fixture.with_extension("");
    let eval = format!(
        "{{module,map_ops_test}} = code:load_abs(\"{}\"), \
         Max = erlang:system_info(max_integer), \
         Result = [map_ops_test:bsr_result(1,-{}), \
                   map_ops_test:bsr_result(-1,-{}), \
                   map_ops_test:bsr_result(Max,0), \
                   map_ops_test:bsr_max_result(1,-{}), \
                   map_ops_test:bsr_max_result(3,-{}), \
                   map_ops_test:bsr_max_result(Max,-1), \
                   map_ops_test:bsr_guard(1,-{},0)], \
         ok = file:write_file(\"/dev/stdout\", term_to_binary(Result)), halt().",
        fixture_stem.display(),
        OTP_MAX_BIGNUM_BITS - 1,
        OTP_MAX_BIGNUM_BITS - 1,
        OTP_MAX_BIGNUM_BITS,
        OTP_MAX_BIGNUM_BITS - 1,
        OTP_MAX_BIGNUM_BITS,
    );
    let output = Command::new(erl)
        .args(["-noshell", "-eval"])
        .arg(eval)
        .output()
        .expect("run pinned OTP maximum-width bsr oracle");
    assert!(
        output.status.success(),
        "OTP maximum-width bsr oracle failed: {}",
        String::from_utf8_lossy(&output.stderr),
    );
    Some(
        erly_etf::decode_with_prefix(&output.stdout)
            .expect("OTP maximum-width bsr oracle emits one ETF list"),
    )
}

fn run_bxor_pinned_otp() -> Option<EtfTerm> {
    let otp = dreamvm_test_toolchain::OtpInstallation::discover()
        .ok()?
        .root()
        .to_path_buf();
    let erl = otp.join("bin/erl");
    erl.is_file().then_some(())?;
    let fixture = dreamvm_test_fixtures::fixture_path(FIXTURE);
    let fixture_stem = fixture.with_extension("");
    let eval = format!(
        "{{module,map_ops_test}} = code:load_abs(\"{}\"), \
         P59 = 1 bsl 59, P100 = 1 bsl 100, P200 = 1 bsl 200, \
         Invalid = {{not_integer,{{nested,42}}}}, \
         Result = [map_ops_test:bxor_result(12,10), \
                   map_ops_test:bxor_result(-7,-3), \
                   map_ops_test:bxor_result(P59,-1), \
                   map_ops_test:bxor_result(-P100,-1), \
                   map_ops_test:bxor_result(-P100,P100), \
                   map_ops_test:bxor_result(P100+255,P100), \
                   map_ops_test:bxor_result(P200,-2), \
                   map_ops_test:bxor_result(Invalid,7), \
                   map_ops_test:bxor_result(7,Invalid), \
                   map_ops_test:bxor_result(1.0,7), \
                   map_ops_test:bxor_guard(-P100,P100,-(1 bsl 101)), \
                   map_ops_test:bxor_guard(Invalid,7,0)], \
         ok = file:write_file(\"/dev/stdout\", term_to_binary(Result)), halt().",
        fixture_stem.display(),
    );
    let output = Command::new(erl)
        .args(["-noshell", "-eval"])
        .arg(eval)
        .output()
        .expect("run pinned OTP bxor oracle");
    assert!(
        output.status.success(),
        "OTP bxor oracle failed: {}",
        String::from_utf8_lossy(&output.stderr),
    );
    Some(erly_etf::decode_with_prefix(&output.stdout).expect("OTP bxor oracle emits one ETF list"))
}

fn run_bxor_max_pinned_otp() -> Option<EtfTerm> {
    let otp = dreamvm_test_toolchain::OtpInstallation::discover()
        .ok()?
        .root()
        .to_path_buf();
    let erl = otp.join("bin/erl");
    erl.is_file().then_some(())?;
    let fixture = dreamvm_test_fixtures::fixture_path(FIXTURE);
    let fixture_stem = fixture.with_extension("");
    let eval = format!(
        "{{module,map_ops_test}} = code:load_abs(\"{}\"), \
         Max = erlang:system_info(max_integer), \
         Result = [map_ops_test:bxor_max_result(Max,-1), \
                   map_ops_test:bxor_result(-Max,-1), \
                   map_ops_test:bxor_guard(Max,-1,0)], \
         ok = file:write_file(\"/dev/stdout\", term_to_binary(Result)), halt().",
        fixture_stem.display(),
    );
    let output = Command::new(erl)
        .args(["-noshell", "-eval"])
        .arg(eval)
        .output()
        .expect("run pinned OTP maximum-width bxor oracle");
    assert!(
        output.status.success(),
        "OTP maximum-width bxor oracle failed: {}",
        String::from_utf8_lossy(&output.stderr),
    );
    Some(
        erly_etf::decode_with_prefix(&output.stdout)
            .expect("OTP maximum-width bxor oracle emits one ETF list"),
    )
}

fn run_div_pinned_otp() -> Option<EtfTerm> {
    let otp = dreamvm_test_toolchain::OtpInstallation::discover()
        .ok()?
        .root()
        .to_path_buf();
    let erl = otp.join("bin/erl");
    erl.is_file().then_some(())?;
    let fixture = dreamvm_test_fixtures::fixture_path(FIXTURE);
    let fixture_stem = fixture.with_extension("");
    let eval = format!(
        "{{module,map_ops_test}} = code:load_abs(\"{}\"), \
         P59 = 1 bsl 59, P60 = 1 bsl 60, P63 = 1 bsl 63, \
         P100 = 1 bsl 100, P200 = 1 bsl 200, \
         Invalid = {{not_integer,{{nested,42}}}}, \
         Result = [map_ops_test:div_result(7,2), \
                   map_ops_test:div_result(-7,2), \
                   map_ops_test:div_result(7,-2), \
                   map_ops_test:div_result(-7,-2), \
                   map_ops_test:div_result(0,-7), \
                   map_ops_test:div_result(-P59,-1), \
                   map_ops_test:div_result(-P60,-1), \
                   map_ops_test:div_result(-P63,-1), \
                   map_ops_test:div_result(P200,P100), \
                   map_ops_test:div_result(-P200-5,P200), \
                   map_ops_test:div_result(P200,2), \
                   map_ops_test:div_result(7,P100), \
                   map_ops_test:div_result(-P59,P100), \
                   map_ops_test:div_result(Invalid,2), \
                   map_ops_test:div_result(7,Invalid), \
                   map_ops_test:div_result(1.0,2), \
                   map_ops_test:div_result(7,1.0), \
                   map_ops_test:div_result(7,0), \
                   map_ops_test:div_guard(-7,2,-3), \
                   map_ops_test:div_guard(7,0,0), \
                   map_ops_test:div_guard(Invalid,2,0)], \
         ok = file:write_file(\"/dev/stdout\", term_to_binary(Result)), halt().",
        fixture_stem.display(),
    );
    let output = Command::new(erl)
        .args(["-noshell", "-eval"])
        .arg(eval)
        .output()
        .expect("run pinned OTP div oracle");
    assert!(
        output.status.success(),
        "OTP div oracle failed: {}",
        String::from_utf8_lossy(&output.stderr),
    );
    Some(erly_etf::decode_with_prefix(&output.stdout).expect("OTP div oracle emits one ETF list"))
}

fn run_div_max_pinned_otp() -> Option<EtfTerm> {
    let otp = dreamvm_test_toolchain::OtpInstallation::discover()
        .ok()?
        .root()
        .to_path_buf();
    let erl = otp.join("bin/erl");
    erl.is_file().then_some(())?;
    let fixture = dreamvm_test_fixtures::fixture_path(FIXTURE);
    let fixture_stem = fixture.with_extension("");
    let eval = format!(
        "{{module,map_ops_test}} = code:load_abs(\"{}\"), \
         Max = erlang:system_info(max_integer), \
         Result = [map_ops_test:div_result(Max,1), \
                   map_ops_test:div_result(Max,-1), \
                   map_ops_test:div_result(-Max,1), \
                   map_ops_test:div_result(-Max,-1), \
                   map_ops_test:div_result(Max,Max), \
                   map_ops_test:div_max_result(Max,0)], \
         ok = file:write_file(\"/dev/stdout\", term_to_binary(Result)), halt().",
        fixture_stem.display(),
    );
    let output = Command::new(erl)
        .args(["-noshell", "-eval"])
        .arg(eval)
        .output()
        .expect("run pinned OTP maximum-width div oracle");
    assert!(
        output.status.success(),
        "OTP maximum-width div oracle failed: {}",
        String::from_utf8_lossy(&output.stderr),
    );
    Some(
        erly_etf::decode_with_prefix(&output.stdout)
            .expect("OTP maximum-width div oracle emits one ETF list"),
    )
}

fn run_rem_pinned_otp() -> Option<EtfTerm> {
    let otp = dreamvm_test_toolchain::OtpInstallation::discover()
        .ok()?
        .root()
        .to_path_buf();
    let erl = otp.join("bin/erl");
    erl.is_file().then_some(())?;
    let fixture = dreamvm_test_fixtures::fixture_path(FIXTURE);
    let fixture_stem = fixture.with_extension("");
    let eval = format!(
        "{{module,map_ops_test}} = code:load_abs(\"{}\"), \
         P59 = 1 bsl 59, P60 = 1 bsl 60, P63 = 1 bsl 63, \
         P100 = 1 bsl 100, P200 = 1 bsl 200, \
         Invalid = {{not_integer,{{nested,42}}}}, \
         Result = [map_ops_test:rem_result(7,3), \
                   map_ops_test:rem_result(7,-3), \
                   map_ops_test:rem_result(-7,3), \
                   map_ops_test:rem_result(-7,-3), \
                   map_ops_test:rem_result(0,-7), \
                   map_ops_test:rem_result(-P59,-1), \
                   map_ops_test:rem_result(-P60,-1), \
                   map_ops_test:rem_result(-P63,-1), \
                   map_ops_test:rem_result(P200+5,P100), \
                   map_ops_test:rem_result(-P200-5,P100), \
                   map_ops_test:rem_result(P200,3), \
                   map_ops_test:rem_result(7,P100), \
                   map_ops_test:rem_result(-P59,P100), \
                   map_ops_test:rem_result(P100+255,P100), \
                   map_ops_test:rem_result(Invalid,2), \
                   map_ops_test:rem_result(7,Invalid), \
                   map_ops_test:rem_result(1.0,2), \
                   map_ops_test:rem_result(7,1.0), \
                   map_ops_test:rem_result(Invalid,0), \
                   map_ops_test:rem_result(P200,0), \
                   map_ops_test:rem_guard(-7,3,-1), \
                   map_ops_test:rem_guard(7,0,0), \
                   map_ops_test:rem_guard(Invalid,2,0)], \
         ok = file:write_file(\"/dev/stdout\", term_to_binary(Result)), halt().",
        fixture_stem.display(),
    );
    let output = Command::new(erl)
        .args(["-noshell", "-eval"])
        .arg(eval)
        .output()
        .expect("run pinned OTP rem oracle");
    assert!(
        output.status.success(),
        "OTP rem oracle failed: {}",
        String::from_utf8_lossy(&output.stderr),
    );
    Some(erly_etf::decode_with_prefix(&output.stdout).expect("OTP rem oracle emits one ETF list"))
}

fn run_rem_max_pinned_otp() -> Option<EtfTerm> {
    let otp = dreamvm_test_toolchain::OtpInstallation::discover()
        .ok()?
        .root()
        .to_path_buf();
    let erl = otp.join("bin/erl");
    erl.is_file().then_some(())?;
    let fixture = dreamvm_test_fixtures::fixture_path(FIXTURE);
    let fixture_stem = fixture.with_extension("");
    let eval = format!(
        "{{module,map_ops_test}} = code:load_abs(\"{}\"), \
         Max = erlang:system_info(max_integer), \
         Result = [map_ops_test:rem_result(Max,1), \
                   map_ops_test:rem_result(Max,-1), \
                   map_ops_test:rem_result(-Max,1), \
                   map_ops_test:rem_result(-Max,-1), \
                   map_ops_test:rem_result(Max,Max-1), \
                   map_ops_test:rem_result(-Max,Max-1), \
                   map_ops_test:rem_result(Max,Max), \
                   map_ops_test:rem_max_result(Max,0)], \
         ok = file:write_file(\"/dev/stdout\", term_to_binary(Result)), halt().",
        fixture_stem.display(),
    );
    let output = Command::new(erl)
        .args(["-noshell", "-eval"])
        .arg(eval)
        .output()
        .expect("run pinned OTP maximum-width rem oracle");
    assert!(
        output.status.success(),
        "OTP maximum-width rem oracle failed: {}",
        String::from_utf8_lossy(&output.stderr),
    );
    Some(
        erly_etf::decode_with_prefix(&output.stdout)
            .expect("OTP maximum-width rem oracle emits one ETF list"),
    )
}

fn run_is_map_key_pinned_otp() -> Option<EtfTerm> {
    let otp = dreamvm_test_toolchain::OtpInstallation::discover()
        .ok()?
        .root()
        .to_path_buf();
    let erl = otp.join("bin/erl");
    erl.is_file().then_some(())?;
    let fixture = dreamvm_test_fixtures::fixture_path(FIXTURE);
    let fixture_stem = fixture.with_extension("");
    let eval = format!(
        "{{module,map_ops_test}} = code:load_abs(\"{}\"), \
         Compound = {{not_integer,{{nested,42}}}}, \
         NonMap = {{not_a_map,{{nested,42}}}}, \
         P100 = 1 bsl 100, \
         ExactNumeric = #{{1 => integer_key, 1.0 => float_key}}, \
         SignedZero = #{{0.0 => positive_zero, -0.0 => negative_zero}}, \
         CompoundMap = #{{Compound => compound_key}}, \
         BigMap = #{{P100 => big_key}}, \
         Hamt = maps:from_list([{{I,I}} || I <- lists:seq(0,39)]), \
         Result = [map_ops_test:is_map_key_result(missing,#{{}}), \
                   map_ops_test:is_map_key_result(1,ExactNumeric), \
                   map_ops_test:is_map_key_result(1.0,ExactNumeric), \
                   map_ops_test:is_map_key_result(1.0,#{{1 => integer_key}}), \
                   map_ops_test:is_map_key_result(1,#{{1.0 => float_key}}), \
                   map_ops_test:is_map_key_result(0.0,SignedZero), \
                   map_ops_test:is_map_key_result(-0.0,SignedZero), \
                   map_ops_test:is_map_key_result(0.0,#{{-0.0 => negative_zero}}), \
                   map_ops_test:is_map_key_result(-0.0,#{{0.0 => positive_zero}}), \
                   map_ops_test:is_map_key_result(Compound,CompoundMap), \
                   map_ops_test:is_map_key_result(P100,BigMap), \
                   map_ops_test:is_map_key_result(0,Hamt), \
                   map_ops_test:is_map_key_result(39,Hamt), \
                   map_ops_test:is_map_key_result(99,Hamt), \
                   map_ops_test:is_map_key_result(Compound,NonMap), \
                   map_ops_test:is_map_key_guard(Compound,CompoundMap), \
                   map_ops_test:is_map_key_guard(99,Hamt), \
                   map_ops_test:is_map_key_guard(Compound,NonMap)], \
         ok = file:write_file(\"/dev/stdout\", term_to_binary(Result)), halt().",
        fixture_stem.display(),
    );
    let output = Command::new(erl)
        .args(["-noshell", "-eval"])
        .arg(eval)
        .output()
        .expect("run pinned OTP is_map_key oracle");
    assert!(
        output.status.success(),
        "OTP is_map_key oracle failed: {}",
        String::from_utf8_lossy(&output.stderr),
    );
    Some(
        erly_etf::decode_with_prefix(&output.stdout)
            .expect("OTP is_map_key oracle emits one ETF list"),
    )
}

fn run_map_get_pinned_otp() -> Option<EtfTerm> {
    let otp = dreamvm_test_toolchain::OtpInstallation::discover()
        .ok()?
        .root()
        .to_path_buf();
    let erl = otp.join("bin/erl");
    erl.is_file().then_some(())?;
    let fixture = dreamvm_test_fixtures::fixture_path(FIXTURE);
    let fixture_stem = fixture.with_extension("");
    let eval = format!(
        "{{module,map_ops_test}} = code:load_abs(\"{}\"), \
         Compound = {{not_integer,{{nested,42}}}}, \
         CompoundValue = {{compound_value,[1,2]}}, \
         NonMap = {{not_a_map,{{nested,42}}}}, \
         P100 = 1 bsl 100, \
         ExactNumeric = #{{1 => integer_value, 1.0 => float_value}}, \
         SignedZero = #{{0.0 => positive_zero_value, -0.0 => negative_zero_value}}, \
         CompoundMap = #{{Compound => CompoundValue}}, \
         BigMap = #{{P100 => big_value}}, \
         Hamt = maps:from_list([{{I,{{hamt_value,I}}}} || I <- lists:seq(0,39)]), \
         Result = [map_ops_test:map_get_result(1,ExactNumeric), \
                   map_ops_test:map_get_result(1.0,ExactNumeric), \
                   map_ops_test:map_get_result(0.0,SignedZero), \
                   map_ops_test:map_get_result(-0.0,SignedZero), \
                   map_ops_test:map_get_result(Compound,CompoundMap), \
                   map_ops_test:map_get_result(P100,BigMap), \
                   map_ops_test:map_get_result(0,Hamt), \
                   map_ops_test:map_get_result(39,Hamt), \
                   map_ops_test:map_get_result(missing,#{{}}), \
                   map_ops_test:map_get_result(1.0,#{{1 => integer_value}}), \
                   map_ops_test:map_get_result(1,#{{1.0 => float_value}}), \
                   map_ops_test:map_get_result(0.0,#{{-0.0 => negative_zero_value}}), \
                   map_ops_test:map_get_result(-0.0,#{{0.0 => positive_zero_value}}), \
                   map_ops_test:map_get_result({{missing,42}},CompoundMap), \
                   map_ops_test:map_get_result(Compound,NonMap), \
                   map_ops_test:map_get_guard(Compound,CompoundMap,CompoundValue), \
                   map_ops_test:map_get_guard(99,Hamt,missing), \
                   map_ops_test:map_get_guard(Compound,NonMap,missing)], \
         ok = file:write_file(\"/dev/stdout\", term_to_binary(Result)), halt().",
        fixture_stem.display(),
    );
    let output = Command::new(erl)
        .args(["-noshell", "-eval"])
        .arg(eval)
        .output()
        .expect("run pinned OTP map_get oracle");
    assert!(
        output.status.success(),
        "OTP map_get oracle failed: {}",
        String::from_utf8_lossy(&output.stderr),
    );
    Some(
        erly_etf::decode_with_prefix(&output.stdout)
            .expect("OTP map_get oracle emits one ETF list"),
    )
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn run_default(harness: &mut Harness, fixture: &str, function: &str, args: &[Term]) -> Term {
    harness
        .run_scheduled(fixture, function, args)
        .result
        .unwrap_or_else(|error| panic!("{function} raised: {error:?}"))
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn run_is_record_small_boundaries_pinned_otp() -> Option<EtfTerm> {
    let otp = dreamvm_test_toolchain::OtpInstallation::discover()
        .ok()?
        .root()
        .to_path_buf();
    let erl = otp.join("bin/erl");
    erl.is_file().then_some(())?;
    let fixture = dreamvm_test_fixtures::fixture_path(NATIVE_RECORD_FIXTURE);
    let fixture_stem = fixture.with_extension("");
    let eval = format!(
        "{{module,native_records}} = code:load_abs(\"{}\"), \
         Result = native_records:is_record_small_boundaries(), \
         ok = file:write_file(\"/dev/stdout\", term_to_binary(Result)), halt().",
        fixture_stem.display(),
    );
    let output = Command::new(erl)
        .args(["-noshell", "-eval"])
        .arg(eval)
        .output()
        .expect("run pinned OTP is_record/3 small-boundary oracle");
    assert!(
        output.status.success(),
        "OTP is_record/3 small-boundary oracle failed: {}",
        String::from_utf8_lossy(&output.stderr),
    );
    Some(
        erly_etf::decode_with_prefix(&output.stdout)
            .expect("OTP is_record/3 small-boundary oracle emits one ETF list"),
    )
}

fn assert_pinned_erl_eval_is_record_routes(erl: &std::path::Path) {
    let eval = "{beam_file,erl_eval,_,_,_,Functions} = beam_disasm:file(code:which(erl_eval)), \
         [Code] = [Body || {function,expr,6,_,Body} <- Functions], \
         true = lists:any(fun({bif,is_record,{f,0},[_,_],_}) -> true; \
                             (_) -> false \
                          end, Code), \
         true = lists:any(fun({call_ext,3,{extfunc,erlang,is_record,3}}) -> true; \
                             (_) -> false \
                          end, Code), \
         halt().";
    let output = Command::new(erl)
        .args(["-noshell", "-eval", eval])
        .output()
        .expect("disassemble pinned erl_eval is_record routes");
    assert!(
        output.status.success(),
        "pinned erl_eval lost its Bif2 or CallExt3 is_record route: {}",
        String::from_utf8_lossy(&output.stderr),
    );
}

fn run_is_record_pinned_otp() -> Option<EtfTerm> {
    let otp = dreamvm_test_toolchain::OtpInstallation::discover()
        .ok()?
        .root()
        .to_path_buf();
    let erl = otp.join("bin/erl");
    erl.is_file().then_some(())?;
    assert_pinned_erl_eval_is_record_routes(&erl);
    let fixture = dreamvm_test_fixtures::fixture_path(FIXTURE);
    let fixture_stem = fixture.with_extension("");
    let eval = format!(
        "{{module,map_ops_test}} = code:load_abs(\"{}\"), \
         Result = map_ops_test:is_record_cases(), \
         ok = file:write_file(\"/dev/stdout\", term_to_binary(Result)), halt().",
        fixture_stem.display(),
    );
    let output = Command::new(erl)
        .args(["-noshell", "-eval"])
        .arg(eval)
        .output()
        .expect("run pinned OTP is_record/2,3 oracle");
    assert!(
        output.status.success(),
        "OTP is_record/2,3 oracle failed: {}",
        String::from_utf8_lossy(&output.stderr),
    );
    Some(
        erly_etf::decode_with_prefix(&output.stdout)
            .expect("OTP is_record/2,3 oracle emits one ETF list"),
    )
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
#[test]
fn default_is_record_three_rejects_dream_inline_values_outside_otp_small_range() {
    let repr =
        dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(NATIVE_RECORD_FIXTURE))
            .expect("parse native_records fixture");
    let bif_table = BifTable::new();
    let is_record = bif_table
        .resolve_bif(&Atom::known("erlang"), &Atom::known("is_record"), 3)
        .expect("default erlang:is_record/3 provider");
    let module = lower(&repr, &bif_table).expect("lower native_records fixture");
    assert!(
        function_body(&module, "capture_is_record_size", 1)
            .iter()
            .any(|instruction| matches!(
                instruction,
                Instruction::CallExt { arity: 3, dest }
                    if dest.arity == 3
                        && dest.bif_ref() == Some(is_record)
                        && module.atom(dest.module).is_some_and(|atom| atom.as_str() == "erlang")
                        && module.atom(dest.function).is_some_and(|atom| atom.as_str() == "is_record")
            )),
        "the real fixture must retain its dynamic erlang:is_record/3 CallExt route",
    );

    let expected = expected_is_record_small_boundary_rows();
    let pinned = run_is_record_small_boundaries_pinned_otp()
        .expect("the pinned OTP is required for the is_record/3 boundary control");
    assert_eq!(pinned, expected);

    let mut harness = Harness::new();
    harness
        .load_fixture(NATIVE_RECORD_FIXTURE)
        .expect("native_records fixture must load");
    let actual = run_default(
        &mut harness,
        NATIVE_RECORD_FIXTURE,
        "is_record_small_boundaries",
        &[],
    );
    let actual = dreamvm_etf::dream_to_etf(&actual)
        .expect("default is_record/3 boundary result is ETF-portable");
    assert_eq!(actual, pinned);
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
#[test]
fn default_is_record_two_and_three_match_pinned_otp_for_tuple_native_and_badarg_routes() {
    let repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(FIXTURE))
        .expect("parse map_ops_test fixture");
    let bif_table = BifTable::new();
    let module = lower(&repr, &bif_table).expect("lower map_ops_test fixture");
    assert_is_record_fixture_routes(&module, &bif_table);

    let expected = expected_is_record_rows();
    let pinned = run_is_record_pinned_otp()
        .expect("the pinned OTP is required for the is_record/2,3 oracle");
    assert_eq!(pinned, expected);

    let mut harness = Harness::new();
    harness
        .load_fixture(FIXTURE)
        .expect("map_ops_test fixture must load");
    let actual = run_default(&mut harness, FIXTURE, "is_record_cases", &[]);
    let actual =
        dreamvm_etf::dream_to_etf(&actual).expect("default is_record/2,3 result is ETF-portable");
    assert_eq!(actual, pinned);
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn run_binary_part_live_match_context_pinned_otp() -> Option<EtfTerm> {
    let otp = dreamvm_test_toolchain::OtpInstallation::discover()
        .ok()?
        .root()
        .to_path_buf();
    let erl = otp.join("bin/erl");
    erl.is_file().then_some(())?;
    let fixture = dreamvm_test_fixtures::fixture_path(BITSTRING_BADARG_FIXTURE);
    let fixture_stem = fixture.with_extension("");
    let eval = format!(
        "{{module,bitstring_badarg}} = code:load_abs(\"{}\"), \
         Result = bitstring_badarg:binary_part_live_match_context(<<16#1fff:13>>), \
         ok = file:write_file(\"/dev/stdout\", term_to_binary(Result)), halt().",
        fixture_stem.display(),
    );
    let output = Command::new(erl)
        .args(["-noshell", "-eval"])
        .arg(eval)
        .output()
        .expect("run pinned OTP live match-context binary_part oracle");
    assert!(
        output.status.success(),
        "OTP live match-context binary_part oracle failed: {}",
        String::from_utf8_lossy(&output.stderr),
    );
    Some(
        erly_etf::decode_with_prefix(&output.stdout)
            .expect("OTP live match-context binary_part oracle emits one ETF binary"),
    )
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
#[test]
fn default_binary_part_live_match_context_matches_pinned_otp() {
    let repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(
        BITSTRING_BADARG_FIXTURE,
    ))
    .expect("parse bitstring_badarg fixture");
    let bif_table = BifTable::new();
    let binary_part = bif_table
        .resolve_bif(&Atom::known("erlang"), &Atom::known("binary_part"), 3)
        .expect("default erlang:binary_part/3 provider");
    let module = lower(&repr, &bif_table).expect("lower bitstring_badarg fixture");
    let body = function_body(&module, "binary_part_live_match_context", 1);
    assert!(
        body.iter()
            .any(|instruction| matches!(instruction, Instruction::BsMatch { .. })),
        "the fixture must advance one live binary match context",
    );
    let mut binary_part_sites =
        body.iter()
            .enumerate()
            .filter_map(|(index, instruction)| match instruction {
                Instruction::GcBif3 { bif, fail, a, .. }
                    if *bif == binary_part && *fail == dreamvm_ir::Label::NO_FAIL =>
                {
                    Some((index, a))
                }
                _ => None,
            });
    let (binary_part_index, binary_part_subject) = binary_part_sites
        .next()
        .expect("the fixture must contain one exception-route binary_part/3 gc_bif3");
    assert!(
        binary_part_sites.next().is_none(),
        "the fixture must contain exactly one binary_part/3 gc_bif3",
    );
    let matchable_tail = body[..binary_part_index]
        .iter()
        .rev()
        .find_map(|instruction| match instruction {
            Instruction::BsMatch { commands, .. } => {
                commands.iter().rev().find_map(|command| match command {
                    dreamvm_ir::BsMatchCommand::GetTail { dst, .. } => Some(*dst),
                    _ => None,
                })
            }
            _ => None,
        })
        .expect("the fixture must bind its matchable tail through bs_match get_tail");
    assert_eq!(
        binary_part_subject,
        &dreamvm_ir::Operand::Register(matchable_tail),
        "binary_part/3 must consume the matchable tail produced by bs_match",
    );
    assert!(
        !body[..binary_part_index]
            .iter()
            .any(|instruction| matches!(instruction, Instruction::BsGetTail { .. })),
        "the success path must not materialize the match-context tail before binary_part/3",
    );

    let expected = EtfTerm::Binary(vec![u8::MAX]);
    let pinned = run_binary_part_live_match_context_pinned_otp()
        .expect("the pinned OTP is required for the binary_part control");
    assert_eq!(pinned, expected);

    let input = dreamvm_etf::etf_to_dream_unindexed(&is_binary_partial(13))
        .expect("the 13-bit input is a DREAM term");
    let mut harness = Harness::new();
    harness
        .load_fixture(BITSTRING_BADARG_FIXTURE)
        .expect("bitstring_badarg fixture must load");
    let actual = run_default(
        &mut harness,
        BITSTRING_BADARG_FIXTURE,
        "binary_part_live_match_context",
        &[input],
    );
    let actual = dreamvm_etf::dream_to_etf(&actual)
        .expect("default live match-context binary_part result is ETF-portable");
    assert_eq!(actual, pinned);
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
#[test]
fn default_binary_part_four_mfas_match_pinned_otp_for_ranges_errors_and_guards() {
    fn to_dream(value: &EtfTerm) -> Term {
        dreamvm_etf::etf_to_dream_unindexed(value).expect("binary_part argument is a DREAM term")
    }

    fn run(harness: &mut Harness, fixture: &str, function: &str, args: &[EtfTerm]) -> EtfTerm {
        let args = args.iter().map(to_dream).collect::<Vec<_>>();
        let value = run_default(harness, fixture, function, &args);
        dreamvm_etf::dream_to_etf(&value).expect("default binary_part result is ETF-portable")
    }

    let mut harness = Harness::new();
    harness
        .load_fixture(FIXTURE)
        .expect("map_ops_test fixture must load");
    harness
        .load_fixture(BITSTRING_BADARG_FIXTURE)
        .expect("bitstring_badarg fixture must load");
    let actual = etf_list(
        binary_part_case_inputs()
            .into_iter()
            .map(|(function, args)| run(&mut harness, FIXTURE, function, &args))
            .collect(),
    );
    let expected = expected_binary_part_rows();
    assert_eq!(actual, expected);

    let thresholds = run(
        &mut harness,
        FIXTURE,
        "binary_part_unaligned_thresholds",
        &[is_binary_partial(533)],
    );
    assert_eq!(thresholds, expected_binary_part_unaligned_thresholds());
    let live = run(
        &mut harness,
        BITSTRING_BADARG_FIXTURE,
        "binary_part_live_match_context",
        &[is_binary_partial(13)],
    );
    assert_eq!(live, EtfTerm::Binary(vec![u8::MAX]));

    let Some((pinned_rows, pinned_thresholds, pinned_live)) = run_binary_part_pinned_otp() else {
        eprintln!("pinned OTP unavailable; four-MFA binary_part oracle excluded precisely");
        return;
    };
    assert_eq!(pinned_rows, expected);
    assert_eq!(pinned_thresholds, thresholds);
    assert_eq!(pinned_live, live);
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
#[test]
fn default_get_map_elements_matches_pinned_otp() {
    let mut harness = Harness::new();
    harness
        .load_fixture(FIXTURE)
        .expect("map_ops_test fixture must load");
    harness
        .load_fixture(SEQUENTIAL_FIXTURE)
        .expect("sequential map fixture must load");
    assert_eq!(
        run_default(
            &mut harness,
            FIXTURE,
            "get_pair",
            &[flat_map(), Term::int(1), Term::int(2)],
        ),
        Term::tuple2(Term::int(10), Term::int(20)),
    );
    assert_eq!(
        run_default(
            &mut harness,
            FIXTURE,
            "get_pair",
            &[hamt_map(), Term::int(0), Term::int(39)],
        ),
        Term::tuple2(Term::int(0), Term::int(390)),
    );
    assert_eq!(
        run_default(
            &mut harness,
            FIXTURE,
            "get_dynamic_literal",
            &[mixed_map(), Term::int(1)],
        ),
        Term::tuple2(Term::int(10), Term::tuple2(atom("literal"), atom("value")),),
    );
    assert_eq!(
        run_default(&mut harness, FIXTURE, "get_from_literal", &[Term::int(1)]),
        Term::tuple2(atom("literal"), atom("value")),
    );
    assert_eq!(
        run_default(
            &mut harness,
            FIXTURE,
            "get_pair_guarded",
            &[hamt_map(), Term::int(0), Term::int(99), atom("sentinel")],
        ),
        Term::tuple2(atom("absent"), atom("sentinel")),
    );
    let sequential =
        Term::map_from_pairs(vec![(atom("a"), Term::int(10)), (atom("b"), Term::int(20))]);
    assert_eq!(
        run_default(
            &mut harness,
            SEQUENTIAL_FIXTURE,
            "success",
            std::slice::from_ref(&sequential),
        ),
        Term::tuple2(Term::int(10), Term::int(20)),
    );
    assert_eq!(
        run_default(
            &mut harness,
            SEQUENTIAL_FIXTURE,
            "partial_miss",
            &[sequential.clone(), atom("sentinel")],
        ),
        Term::int(10),
    );
    assert_eq!(
        run_default(&mut harness, SEQUENTIAL_FIXTURE, "xy_alias", &[sequential],),
        Term::tuple2(Term::int(10), Term::int(20)),
    );

    let Some(output) = run_pinned_otp() else {
        eprintln!("pinned OTP unavailable; get_map_elements oracle excluded precisely");
        return;
    };
    assert_eq!(
        output,
        "{10,20}\n{0,390}\n{10,{literal,value}}\n{literal,value}\n{absent,sentinel}\n{10,20}\n10\n{10,20}\n",
    );
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
#[test]
fn default_hd_matches_pinned_otp_for_proper_improper_badarg_and_guards() {
    fn to_dream(value: &EtfTerm) -> Term {
        dreamvm_etf::etf_to_dream_unindexed(value).expect("hd argument is a DREAM term")
    }

    fn run(harness: &mut Harness, function: &str, args: &[EtfTerm]) -> EtfTerm {
        let args = args.iter().map(to_dream).collect::<Vec<_>>();
        let value = run_default(harness, FIXTURE, function, &args);
        dreamvm_etf::dream_to_etf(&value).expect("default hd result is ETF-portable")
    }

    let mut harness = Harness::new();
    harness
        .load_fixture(FIXTURE)
        .expect("map_ops_test fixture must load");
    let improper = hd_improper_list();
    let head = hd_compound_head();
    let nonlist = compound_non_integer();
    let actual = etf_list(vec![
        run(
            &mut harness,
            "hd_result",
            &[etf_list(vec![etf_atom("first"), etf_atom("second")])],
        ),
        run(&mut harness, "hd_result", std::slice::from_ref(&improper)),
        run(&mut harness, "hd_result", &[EtfTerm::Nil]),
        run(&mut harness, "hd_result", std::slice::from_ref(&nonlist)),
        run(&mut harness, "hd_guard", &[improper, head]),
        run(
            &mut harness,
            "hd_guard",
            &[EtfTerm::Nil, etf_atom("missing")],
        ),
        run(&mut harness, "hd_guard", &[nonlist, etf_atom("missing")]),
    ]);

    let expected = expected_hd_rows();
    assert_eq!(actual, expected);
    let Some(pinned) = run_hd_pinned_otp() else {
        eprintln!("pinned OTP unavailable; hd oracle excluded precisely");
        return;
    };
    assert_eq!(pinned, expected);
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
#[test]
fn default_tl_matches_pinned_otp_for_proper_improper_badarg_and_guards() {
    fn to_dream(value: &EtfTerm) -> Term {
        dreamvm_etf::etf_to_dream_unindexed(value).expect("tl argument is a DREAM term")
    }

    fn run(harness: &mut Harness, function: &str, args: &[EtfTerm]) -> EtfTerm {
        let args = args.iter().map(to_dream).collect::<Vec<_>>();
        let value = run_default(harness, FIXTURE, function, &args);
        dreamvm_etf::dream_to_etf(&value).expect("default tl result is ETF-portable")
    }

    let mut harness = Harness::new();
    harness
        .load_fixture(FIXTURE)
        .expect("map_ops_test fixture must load");
    let compound_tail = tl_compound_tail();
    let compound_improper = tl_improper(compound_tail.clone());
    let noncons = compound_non_integer();
    let actual = etf_list(vec![
        run(
            &mut harness,
            "tl_result",
            &[etf_list(vec![
                etf_atom("first"),
                etf_atom("second"),
                etf_atom("third"),
            ])],
        ),
        run(
            &mut harness,
            "tl_result",
            &[etf_list(vec![etf_atom("only")])],
        ),
        run(
            &mut harness,
            "tl_result",
            &[tl_improper(etf_atom("tail_atom"))],
        ),
        run(
            &mut harness,
            "tl_result",
            std::slice::from_ref(&compound_improper),
        ),
        run(
            &mut harness,
            "tl_result",
            &[tl_improper(etf_power_of_two(100, false))],
        ),
        run(&mut harness, "tl_result", &[EtfTerm::Nil]),
        run(&mut harness, "tl_result", std::slice::from_ref(&noncons)),
        run(
            &mut harness,
            "tl_guard",
            &[compound_improper, compound_tail],
        ),
        run(
            &mut harness,
            "tl_guard",
            &[EtfTerm::Nil, etf_atom("missing")],
        ),
        run(&mut harness, "tl_guard", &[noncons, etf_atom("missing")]),
    ]);

    let expected = expected_tl_rows();
    assert_eq!(actual, expected);
    let Some(pinned) = run_tl_pinned_otp() else {
        eprintln!("pinned OTP unavailable; tl oracle excluded precisely");
        return;
    };
    assert_eq!(pinned, expected);
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
#[test]
fn default_tuple_size_matches_pinned_otp_for_tuple_badarg_and_guards() {
    fn to_dream(value: &EtfTerm) -> Term {
        dreamvm_etf::etf_to_dream_unindexed(value).expect("tuple_size argument is a DREAM term")
    }

    fn run(harness: &mut Harness, function: &str, args: &[EtfTerm]) -> EtfTerm {
        let args = args.iter().map(to_dream).collect::<Vec<_>>();
        let value = run_default(harness, FIXTURE, function, &args);
        dreamvm_etf::dream_to_etf(&value).expect("default tuple_size result is ETF-portable")
    }

    let mut harness = Harness::new();
    harness
        .load_fixture(FIXTURE)
        .expect("map_ops_test fixture must load");
    let nested = tuple_size_nested_tuple();
    let non_tuple = tuple_size_compound_non_tuple();
    let actual = etf_list(vec![
        run(&mut harness, "tuple_size_result", &[EtfTerm::Tuple(vec![])]),
        run(
            &mut harness,
            "tuple_size_result",
            &[EtfTerm::Tuple(vec![etf_atom("one")])],
        ),
        run(
            &mut harness,
            "tuple_size_result",
            std::slice::from_ref(&nested),
        ),
        run(
            &mut harness,
            "tuple_size_result",
            std::slice::from_ref(&non_tuple),
        ),
        run(&mut harness, "tuple_size_guard", &[nested, etf_integer(3)]),
        run(
            &mut harness,
            "tuple_size_guard",
            &[non_tuple, etf_integer(0)],
        ),
    ]);
    let expected = expected_tuple_size_rows();
    assert_eq!(actual, expected);
    let Some(pinned) = run_tuple_size_pinned_otp() else {
        eprintln!("pinned OTP unavailable; tuple_size oracle excluded precisely");
        return;
    };
    assert_eq!(pinned, expected);
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
#[test]
fn default_not_matches_pinned_otp_for_booleans_badarg_and_guards() {
    fn to_dream(value: &EtfTerm) -> Term {
        dreamvm_etf::etf_to_dream_unindexed(value).expect("not argument is a DREAM term")
    }

    fn run(harness: &mut Harness, function: &str, args: &[EtfTerm]) -> EtfTerm {
        let args = args.iter().map(to_dream).collect::<Vec<_>>();
        let value = run_default(harness, FIXTURE, function, &args);
        dreamvm_etf::dream_to_etf(&value).expect("default not result is ETF-portable")
    }

    let mut harness = Harness::new();
    harness
        .load_fixture(FIXTURE)
        .expect("map_ops_test fixture must load");
    let compound = compound_non_integer();
    let mut actual = [
        etf_atom("true"),
        etf_atom("false"),
        etf_atom("ok"),
        etf_atom("undefined"),
        etf_atom("TRUE"),
        compound.clone(),
        etf_integer(42),
    ]
    .into_iter()
    .map(|argument| run(&mut harness, "not_result", &[argument]))
    .collect::<Vec<_>>();
    actual.push(run(
        &mut harness,
        "not_guard",
        &[etf_atom("true"), etf_atom("false")],
    ));
    actual.push(run(
        &mut harness,
        "not_guard",
        &[etf_atom("false"), etf_atom("true")],
    ));
    actual.push(run(
        &mut harness,
        "not_guard",
        &[etf_atom("ok"), etf_atom("false")],
    ));
    actual.push(run(
        &mut harness,
        "not_guard",
        &[compound, etf_atom("false")],
    ));

    let expected = expected_not_rows();
    assert_eq!(etf_list(actual), expected);
    let Some(pinned) = run_not_pinned_otp() else {
        eprintln!("pinned OTP unavailable; not oracle excluded precisely");
        return;
    };
    assert_eq!(pinned, expected);
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
#[test]
fn default_and_matches_pinned_otp_for_strict_booleans_badarg_and_guards() {
    fn to_dream(value: &EtfTerm) -> Term {
        dreamvm_etf::etf_to_dream_unindexed(value).expect("and argument is a DREAM term")
    }

    fn run(harness: &mut Harness, function: &str, args: &[EtfTerm]) -> EtfTerm {
        let args = args.iter().map(to_dream).collect::<Vec<_>>();
        let value = run_default(harness, FIXTURE, function, &args);
        dreamvm_etf::dream_to_etf(&value).expect("default and result is ETF-portable")
    }

    let mut harness = Harness::new();
    harness
        .load_fixture(FIXTURE)
        .expect("map_ops_test fixture must load");
    let mut actual = and_expression_cases()
        .into_iter()
        .map(|(left, right)| run(&mut harness, "and_result", &[left, right]))
        .collect::<Vec<_>>();
    actual.extend(
        and_guard_cases()
            .into_iter()
            .map(|(left, right, expected)| {
                run(&mut harness, "and_guard", &[left, right, expected])
            }),
    );

    let expected = expected_and_rows();
    assert_eq!(etf_list(actual), expected);
    let Some(pinned) = run_and_pinned_otp() else {
        eprintln!("pinned OTP unavailable; and oracle excluded precisely");
        return;
    };
    assert_eq!(pinned, expected);
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
#[test]
fn default_or_matches_pinned_otp_for_strict_booleans_badarg_and_guards() {
    fn to_dream(value: &EtfTerm) -> Term {
        dreamvm_etf::etf_to_dream_unindexed(value).expect("or argument is a DREAM term")
    }

    fn run(harness: &mut Harness, function: &str, args: &[EtfTerm]) -> EtfTerm {
        let args = args.iter().map(to_dream).collect::<Vec<_>>();
        let value = run_default(harness, FIXTURE, function, &args);
        dreamvm_etf::dream_to_etf(&value).expect("default or result is ETF-portable")
    }

    let mut harness = Harness::new();
    harness
        .load_fixture(FIXTURE)
        .expect("map_ops_test fixture must load");
    let mut actual = or_expression_cases()
        .into_iter()
        .map(|(left, right)| run(&mut harness, "or_result", &[left, right]))
        .collect::<Vec<_>>();
    actual.extend(
        or_guard_cases()
            .into_iter()
            .map(|(left, right, expected)| run(&mut harness, "or_guard", &[left, right, expected])),
    );

    let expected = expected_or_rows();
    assert_eq!(etf_list(actual), expected);
    let Some(pinned) = run_or_pinned_otp() else {
        eprintln!("pinned OTP unavailable; or oracle excluded precisely");
        return;
    };
    assert_eq!(pinned, expected);
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
#[test]
fn default_is_list_matches_pinned_otp_for_nil_cons_and_guard_routes() {
    fn to_dream(value: &EtfTerm) -> Term {
        dreamvm_etf::etf_to_dream_unindexed(value).expect("is_list argument is a DREAM term")
    }

    fn run(harness: &mut Harness, function: &str, argument: EtfTerm) -> EtfTerm {
        let value = run_default(harness, FIXTURE, function, &[to_dream(&argument)]);
        dreamvm_etf::dream_to_etf(&value).expect("default is_list result is ETF-portable")
    }

    let mut harness = Harness::new();
    harness
        .load_fixture(FIXTURE)
        .expect("map_ops_test fixture must load");
    let mut actual = is_list_expression_cases()
        .into_iter()
        .map(|(argument, _)| run(&mut harness, "is_list_result", argument))
        .collect::<Vec<_>>();
    actual.extend(
        is_list_guard_cases()
            .into_iter()
            .map(|(argument, _)| run(&mut harness, "is_list_guard", argument)),
    );

    let expected = expected_is_list_rows();
    assert_eq!(etf_list(actual), expected);
    let Some(pinned) = run_is_list_pinned_otp() else {
        eprintln!("pinned OTP unavailable; is_list oracle excluded precisely");
        return;
    };
    assert_eq!(pinned, expected);
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
#[test]
fn default_is_integer_matches_pinned_otp_for_value_and_guard_routes() {
    fn to_dream(value: &EtfTerm) -> Term {
        dreamvm_etf::etf_to_dream_unindexed(value).expect("is_integer argument is a DREAM term")
    }

    fn run(harness: &mut Harness, function: &str, argument: EtfTerm) -> EtfTerm {
        let value = run_default(harness, FIXTURE, function, &[to_dream(&argument)]);
        dreamvm_etf::dream_to_etf(&value).expect("default is_integer result is ETF-portable")
    }

    let mut harness = Harness::new();
    harness
        .load_fixture(FIXTURE)
        .expect("map_ops_test fixture must load");
    let mut actual = is_integer_expression_cases()
        .into_iter()
        .map(|(argument, _)| run(&mut harness, "is_integer_result", argument))
        .collect::<Vec<_>>();
    actual.extend(
        is_integer_guard_cases()
            .into_iter()
            .map(|argument| run(&mut harness, "is_integer_guard", argument)),
    );

    let expected = expected_is_integer_rows();
    assert_eq!(etf_list(actual), expected);
    let Some(pinned) = run_is_integer_pinned_otp() else {
        eprintln!("pinned OTP unavailable; is_integer oracle excluded precisely");
        return;
    };
    assert_eq!(pinned, expected);
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
#[test]
fn default_is_number_matches_pinned_otp_for_integer_float_and_guard_routes() {
    fn to_dream(value: &EtfTerm) -> Term {
        dreamvm_etf::etf_to_dream_unindexed(value).expect("is_number argument is a DREAM term")
    }

    fn run(harness: &mut Harness, function: &str, argument: EtfTerm) -> EtfTerm {
        let value = run_default(harness, FIXTURE, function, &[to_dream(&argument)]);
        dreamvm_etf::dream_to_etf(&value).expect("default is_number result is ETF-portable")
    }

    let mut harness = Harness::new();
    harness
        .load_fixture(FIXTURE)
        .expect("map_ops_test fixture must load");
    let mut actual = is_number_expression_cases()
        .into_iter()
        .map(|(argument, _)| run(&mut harness, "is_number_result", argument))
        .collect::<Vec<_>>();
    actual.extend(
        is_number_guard_cases()
            .into_iter()
            .map(|(argument, _)| run(&mut harness, "is_number_guard", argument)),
    );

    let expected = expected_is_number_rows();
    assert_eq!(etf_list(actual), expected);
    let Some(pinned) = run_is_number_pinned_otp() else {
        eprintln!("pinned OTP unavailable; is_number oracle excluded precisely");
        return;
    };
    assert_eq!(pinned, expected);
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
#[test]
fn default_is_tuple_matches_pinned_otp_for_tuple_native_record_identity_and_guard_routes() {
    fn to_dream(value: &EtfTerm) -> Term {
        dreamvm_etf::etf_to_dream_unindexed(value).expect("is_tuple argument is a DREAM term")
    }

    fn run(harness: &mut Harness, function: &str, argument: EtfTerm) -> EtfTerm {
        let value = run_default(harness, FIXTURE, function, &[to_dream(&argument)]);
        dreamvm_etf::dream_to_etf(&value).expect("default is_tuple result is ETF-portable")
    }

    let mut harness = Harness::new();
    harness
        .load_fixture(FIXTURE)
        .expect("map_ops_test fixture must load");
    let mut actual = is_tuple_expression_cases()
        .into_iter()
        .map(|(argument, _)| run(&mut harness, "is_tuple_result", argument))
        .collect::<Vec<_>>();
    actual.push(
        dreamvm_etf::dream_to_etf(&run_default(
            &mut harness,
            FIXTURE,
            "is_tuple_native_record_result",
            &[],
        ))
        .expect("default native-record observation is ETF-portable"),
    );
    for function in ["is_tuple_fun_result", "is_tuple_pid_result"] {
        actual.push(
            dreamvm_etf::dream_to_etf(&run_default(&mut harness, FIXTURE, function, &[]))
                .expect("default identity observation is ETF-portable"),
        );
    }
    actual.extend(
        is_tuple_guard_cases()
            .into_iter()
            .map(|(argument, _)| run(&mut harness, "is_tuple_guard", argument)),
    );

    let expected = expected_is_tuple_rows();
    assert_eq!(etf_list(actual), expected);
    let Some(pinned) = run_is_tuple_pinned_otp() else {
        eprintln!("pinned OTP unavailable; is_tuple oracle excluded precisely");
        return;
    };
    assert_eq!(pinned, expected);
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
#[test]
fn default_list_to_atom_matches_pinned_otp_for_gc_call_errors_and_repeat_create() {
    fn to_dream(value: &EtfTerm) -> Term {
        dreamvm_etf::etf_to_dream_unindexed(value).expect("list_to_atom argument is a DREAM term")
    }

    let mut harness = Harness::new();
    harness
        .load_fixture(FIXTURE)
        .expect("map_ops_test fixture must load");
    let actual = list_to_atom_invocations()
        .into_iter()
        .map(|(function, argument)| {
            let value = run_default(&mut harness, FIXTURE, function, &[to_dream(&argument)]);
            dreamvm_etf::dream_to_etf(&value).expect("default list_to_atom result is ETF-portable")
        })
        .collect::<Vec<_>>();

    let expected = expected_list_to_atom_rows();
    assert_eq!(etf_list(actual), expected);
    let Some(pinned) = run_list_to_atom_pinned_otp() else {
        eprintln!("pinned OTP unavailable; list_to_atom oracle excluded precisely");
        return;
    };
    assert_eq!(pinned, expected);
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
#[test]
fn default_is_binary_matches_pinned_otp_for_alignment_subbinaries_and_guards() {
    fn to_dream(value: &EtfTerm) -> Term {
        dreamvm_etf::etf_to_dream_unindexed(value).expect("is_binary argument is a DREAM term")
    }

    fn run(harness: &mut Harness, function: &str, argument: EtfTerm) -> EtfTerm {
        let value = run_default(harness, FIXTURE, function, &[to_dream(&argument)]);
        dreamvm_etf::dream_to_etf(&value).expect("default is_binary result is ETF-portable")
    }

    let mut harness = Harness::new();
    harness
        .load_fixture(FIXTURE)
        .expect("map_ops_test fixture must load");
    let compound = compound_non_integer();
    let actual = etf_list(vec![
        run(&mut harness, "is_binary_result", EtfTerm::Binary(vec![])),
        run(
            &mut harness,
            "is_binary_result",
            EtfTerm::Binary(vec![1, 2, 3]),
        ),
        run(
            &mut harness,
            "is_binary_zero_sub_binary",
            EtfTerm::Binary(vec![0]),
        ),
        run(
            &mut harness,
            "is_binary_unaligned_sub_binary",
            EtfTerm::Binary(vec![0xd5, 0xa6]),
        ),
        run(
            &mut harness,
            "is_binary_bitstring_result",
            is_binary_partial(3),
        ),
        run(
            &mut harness,
            "is_binary_bitstring_result",
            is_binary_partial(9),
        ),
        run(&mut harness, "is_binary_result", compound.clone()),
        run(&mut harness, "is_binary_guard", EtfTerm::Binary(vec![1, 2])),
        run(&mut harness, "is_binary_guard", is_binary_partial(3)),
        run(&mut harness, "is_binary_guard", compound),
    ]);

    let expected = expected_is_binary_rows();
    assert_eq!(actual, expected);
    let Some(pinned) = run_is_binary_pinned_otp() else {
        eprintln!("pinned OTP unavailable; is_binary oracle excluded precisely");
        return;
    };
    assert_eq!(pinned, expected);
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
#[test]
fn default_bit_size_matches_pinned_otp_for_bitstrings_contexts_badarg_and_guard() {
    fn to_dream(value: &EtfTerm) -> Term {
        dreamvm_etf::etf_to_dream_unindexed(value).expect("bit_size argument is a DREAM term")
    }

    fn run(harness: &mut Harness, function: &str, argument: EtfTerm) -> EtfTerm {
        let value = run_default(harness, FIXTURE, function, &[to_dream(&argument)]);
        dreamvm_etf::dream_to_etf(&value).expect("default bit_size result is ETF-portable")
    }

    let mut harness = Harness::new();
    harness
        .load_fixture(FIXTURE)
        .expect("map_ops_test fixture must load");
    let invalid = compound_non_integer();
    let partial3 = is_binary_partial(3);
    let partial9 = is_binary_partial(9);
    let actual = etf_list(vec![
        run(&mut harness, "bit_size_result", EtfTerm::Binary(vec![])),
        run(
            &mut harness,
            "bit_size_result",
            EtfTerm::Binary(vec![1, 2, 3]),
        ),
        run(
            &mut harness,
            "bit_size_sub_binary",
            EtfTerm::Binary(vec![0]),
        ),
        run(
            &mut harness,
            "bit_size_sub_binary",
            EtfTerm::Binary(vec![0, 1, 2, 3]),
        ),
        run(
            &mut harness,
            "bit_size_tail_3",
            EtfTerm::Binary(vec![0b1010_0000]),
        ),
        run(
            &mut harness,
            "bit_size_tail_9",
            EtfTerm::Binary(vec![0b1100_1000, 0xff]),
        ),
        run(&mut harness, "bit_size_result", partial3),
        run(&mut harness, "bit_size_result", partial9.clone()),
        run(&mut harness, "bit_size_result", invalid.clone()),
        run(&mut harness, "bit_size_guard", partial9),
        run(&mut harness, "bit_size_guard", invalid),
    ]);

    let expected = expected_bit_size_rows();
    assert_eq!(actual, expected);
    let Some(pinned) = run_bit_size_pinned_otp() else {
        eprintln!("pinned OTP unavailable; bit_size oracle excluded precisely");
        return;
    };
    assert_eq!(pinned, expected);
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
#[test]
fn default_is_function_arity_invalid_guards_match_pinned_otp_fail_labels() {
    fn to_dream(value: &EtfTerm) -> Term {
        dreamvm_etf::etf_to_dream_unindexed(value)
            .expect("is_function/2 guard argument is a DREAM term")
    }

    fn run(harness: &mut Harness, arity: EtfTerm) -> EtfTerm {
        let value = run_default(
            harness,
            FIXTURE,
            "is_function_arity_guard_probe",
            &[to_dream(&compound_non_integer()), to_dream(&arity)],
        );
        dreamvm_etf::dream_to_etf(&value)
            .expect("default invalid is_function/2 guard result is ETF-portable")
    }

    let mut harness = Harness::new();
    harness
        .load_fixture(FIXTURE)
        .expect("map_ops_test fixture must load");
    let actual = etf_list(vec![
        run(&mut harness, etf_power_of_two(59, false)),
        run(&mut harness, etf_atom("not_an_arity")),
    ]);
    let expected = expected_is_function_invalid_guard_rows();
    let pinned = run_is_function_invalid_guard_pinned_otp()
        .expect("the pinned OTP is required for the is_function/2 red-first oracle");
    assert_eq!(pinned, expected);
    assert_eq!(actual, pinned);
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
#[test]
fn default_is_function_arity_matches_pinned_otp_for_funs_validation_and_guards() {
    fn to_dream(value: &EtfTerm) -> Term {
        dreamvm_etf::etf_to_dream_unindexed(value).expect("is_function/2 argument is a DREAM term")
    }

    fn run(harness: &mut Harness, function: &str, args: &[EtfTerm]) -> EtfTerm {
        let args = args.iter().map(to_dream).collect::<Vec<_>>();
        let value = run_default(harness, FIXTURE, function, &args);
        dreamvm_etf::dream_to_etf(&value).expect("default is_function/2 result is ETF-portable")
    }

    let mut harness = Harness::new();
    harness
        .load_fixture(FIXTURE)
        .expect("map_ops_test fixture must load");
    let compound = compound_non_integer();
    let actual = etf_list(vec![
        run(&mut harness, "is_function_local_result", &[etf_integer(1)]),
        run(&mut harness, "is_function_local_result", &[etf_integer(0)]),
        run(
            &mut harness,
            "is_function_external_result",
            &[etf_integer(1)],
        ),
        run(
            &mut harness,
            "is_function_external_result",
            &[etf_integer(0)],
        ),
        run(
            &mut harness,
            "is_function_local_result",
            &[etf_integer(256)],
        ),
        run(
            &mut harness,
            "is_function_external_result",
            &[etf_power_of_two(59, false)],
        ),
        run(
            &mut harness,
            "is_function_local_result",
            &[etf_power_of_two(80, false)],
        ),
        run(
            &mut harness,
            "is_function_arity_result",
            &[compound.clone(), etf_integer(1)],
        ),
        run(
            &mut harness,
            "is_function_arity_result",
            &[compound.clone(), etf_integer(-1)],
        ),
        run(
            &mut harness,
            "is_function_arity_result",
            &[compound.clone(), etf_negative_power_of_two_plus_low(59, 1)],
        ),
        run(
            &mut harness,
            "is_function_arity_result",
            &[compound.clone(), etf_power_of_two(80, true)],
        ),
        run(
            &mut harness,
            "is_function_arity_result",
            &[compound.clone(), etf_atom("not_an_arity")],
        ),
        run(&mut harness, "is_function_local_guard", &[etf_integer(1)]),
        run(&mut harness, "is_function_local_guard", &[etf_integer(0)]),
        run(
            &mut harness,
            "is_function_external_guard",
            &[etf_integer(1)],
        ),
        run(
            &mut harness,
            "is_function_external_guard",
            &[etf_integer(0)],
        ),
        run(
            &mut harness,
            "is_function_arity_guard_probe",
            &[compound.clone(), etf_power_of_two(59, false)],
        ),
        run(
            &mut harness,
            "is_function_arity_guard_probe",
            &[compound.clone(), etf_atom("not_an_arity")],
        ),
        run(&mut harness, "is_function_local_fixed_guard", &[]),
        run(&mut harness, "is_function_arity_fixed_guard", &[compound]),
    ]);

    let expected = expected_is_function_arity_rows();
    assert_eq!(actual, expected);
    let Some(pinned) = run_is_function_arity_pinned_otp() else {
        eprintln!("pinned OTP unavailable; is_function/2 oracle excluded precisely");
        return;
    };
    assert_eq!(pinned, expected);
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
#[test]
fn default_is_integer_range_matches_pinned_otp_for_bounds_badarg_and_guards() {
    fn to_dream(value: &EtfTerm) -> Term {
        dreamvm_etf::etf_to_dream_unindexed(value).expect("is_integer/3 argument is a DREAM term")
    }

    fn run(harness: &mut Harness, function: &str, args: &[EtfTerm]) -> EtfTerm {
        let args = args.iter().map(to_dream).collect::<Vec<_>>();
        let value = run_default(harness, FIXTURE, function, &args);
        dreamvm_etf::dream_to_etf(&value).expect("default is_integer/3 result is ETF-portable")
    }

    let mut harness = Harness::new();
    harness
        .load_fixture(FIXTURE)
        .expect("map_ops_test fixture must load");
    let mut actual = is_integer_range_cases()
        .into_iter()
        .map(|(value, lower, upper, _)| {
            run(
                &mut harness,
                "is_integer_range_result",
                &[value, lower, upper],
            )
        })
        .collect::<Vec<_>>();
    actual.extend(
        is_integer_range_badarg_cases()
            .into_iter()
            .map(|(value, lower, upper)| {
                run(
                    &mut harness,
                    "is_integer_range_result",
                    &[value, lower, upper],
                )
            }),
    );
    actual.extend(
        is_integer_range_guard_cases()
            .into_iter()
            .map(|(value, lower, upper, _)| {
                run(
                    &mut harness,
                    "is_integer_range_guard",
                    &[value, lower, upper],
                )
            }),
    );

    let expected = expected_is_integer_range_rows();
    assert_eq!(etf_list(actual), expected);
    let Some(pinned) = run_is_integer_range_pinned_otp() else {
        eprintln!("pinned OTP unavailable; is_integer/3 oracle excluded precisely");
        return;
    };
    assert_eq!(pinned, expected);
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
#[test]
fn default_is_atom_matches_pinned_otp_for_value_and_guard_routes() {
    fn to_dream(value: &EtfTerm) -> Term {
        dreamvm_etf::etf_to_dream_unindexed(value).expect("is_atom argument is a DREAM term")
    }

    fn run(harness: &mut Harness, function: &str, argument: EtfTerm) -> EtfTerm {
        let value = run_default(harness, FIXTURE, function, &[to_dream(&argument)]);
        dreamvm_etf::dream_to_etf(&value).expect("default is_atom result is ETF-portable")
    }

    let mut harness = Harness::new();
    harness
        .load_fixture(FIXTURE)
        .expect("map_ops_test fixture must load");
    let mut actual = is_atom_expression_cases()
        .into_iter()
        .map(|(argument, _)| run(&mut harness, "is_atom_result", argument))
        .collect::<Vec<_>>();
    actual.extend(
        is_atom_guard_cases()
            .into_iter()
            .map(|(argument, _)| run(&mut harness, "is_atom_guard", argument)),
    );

    let expected = expected_is_atom_rows();
    assert_eq!(etf_list(actual), expected);
    let Some(pinned) = run_is_atom_pinned_otp() else {
        eprintln!("pinned OTP unavailable; is_atom oracle excluded precisely");
        return;
    };
    assert_eq!(pinned, expected);
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
#[test]
fn default_is_boolean_matches_pinned_otp_for_value_and_guard_routes() {
    fn to_dream(value: &EtfTerm) -> Term {
        dreamvm_etf::etf_to_dream_unindexed(value).expect("is_boolean argument is a DREAM term")
    }

    fn run(harness: &mut Harness, function: &str, argument: EtfTerm) -> EtfTerm {
        let value = run_default(harness, FIXTURE, function, &[to_dream(&argument)]);
        dreamvm_etf::dream_to_etf(&value).expect("default is_boolean result is ETF-portable")
    }

    let mut harness = Harness::new();
    harness
        .load_fixture(FIXTURE)
        .expect("map_ops_test fixture must load");
    let mut actual = is_boolean_expression_cases()
        .into_iter()
        .map(|(argument, _)| run(&mut harness, "is_boolean_result", argument))
        .collect::<Vec<_>>();
    actual.extend(
        is_boolean_guard_cases()
            .into_iter()
            .map(|(argument, _)| run(&mut harness, "is_boolean_guard", argument)),
    );

    let expected = expected_is_boolean_rows();
    assert_eq!(etf_list(actual), expected);
    let Some(pinned) = run_is_boolean_pinned_otp() else {
        eprintln!("pinned OTP unavailable; is_boolean oracle excluded precisely");
        return;
    };
    assert_eq!(pinned, expected);
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
#[test]
fn default_abs_matches_pinned_otp_for_numeric_badarg_and_guards() {
    fn to_dream(value: &EtfTerm) -> Term {
        dreamvm_etf::etf_to_dream_unindexed(value).expect("abs argument is a DREAM term")
    }

    fn run(harness: &mut Harness, function: &str, args: &[EtfTerm]) -> EtfTerm {
        let args = args.iter().map(to_dream).collect::<Vec<_>>();
        let value = run_default(harness, FIXTURE, function, &args);
        dreamvm_etf::dream_to_etf(&value).expect("default abs result is ETF-portable")
    }

    let mut harness = Harness::new();
    harness
        .load_fixture(FIXTURE)
        .expect("map_ops_test fixture must load");
    let mut actual = abs_expression_cases()
        .into_iter()
        .map(|(argument, _)| run(&mut harness, "abs_result", &[argument]))
        .collect::<Vec<_>>();
    for (index, argument) in [(10, "+0.0"), (11, "-0.0")] {
        assert_eq!(
            actual.get(index),
            Some(&etf_ok(etf_float(0.0))),
            "abs({argument}) must return the bit-exact positive-zero float",
        );
    }
    let invalid = compound_non_integer();
    actual.push(run(
        &mut harness,
        "abs_result",
        std::slice::from_ref(&invalid),
    ));
    actual.push(run(
        &mut harness,
        "abs_guard",
        &[etf_power_of_two(100, true), etf_power_of_two(100, false)],
    ));
    actual.push(run(&mut harness, "abs_guard", &[invalid, etf_integer(0)]));

    let expected = expected_abs_rows();
    assert_eq!(etf_list(actual), expected);
    let Some(pinned) = run_abs_pinned_otp() else {
        eprintln!("pinned OTP unavailable; abs oracle excluded precisely");
        return;
    };
    assert_eq!(pinned, expected);
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
#[test]
fn default_abs_matches_pinned_otp_at_the_maximum_bignum_boundary() {
    fn to_dream(value: &EtfTerm) -> Term {
        dreamvm_etf::etf_to_dream_unindexed(value).expect("maximum abs argument is a DREAM term")
    }

    fn run(harness: &mut Harness, argument: EtfTerm) -> EtfTerm {
        let value = run_default(harness, FIXTURE, "abs_result", &[to_dream(&argument)]);
        dreamvm_etf::dream_to_etf(&value).expect("maximum abs result is ETF-portable")
    }

    let mut harness = Harness::new();
    harness
        .load_fixture(FIXTURE)
        .expect("map_ops_test fixture must load");
    let actual = etf_list(vec![
        run(&mut harness, etf_max_bignum(false)),
        run(&mut harness, etf_max_bignum(true)),
    ]);
    let expected = expected_abs_max_rows();
    assert_eq!(actual, expected);
    let Some(pinned) = run_abs_max_pinned_otp() else {
        eprintln!("pinned OTP unavailable; maximum-width abs oracle excluded precisely");
        return;
    };
    assert_eq!(pinned, expected);
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
#[test]
fn default_float_matches_pinned_otp_for_identity_rounding_overflow_badarg_and_guards() {
    fn to_dream(value: &EtfTerm) -> Term {
        dreamvm_etf::etf_to_dream_unindexed(value).expect("float argument is a DREAM term")
    }

    fn run(harness: &mut Harness, function: &str, args: &[EtfTerm]) -> EtfTerm {
        let args = args.iter().map(to_dream).collect::<Vec<_>>();
        let value = run_default(harness, FIXTURE, function, &args);
        dreamvm_etf::dream_to_etf(&value).expect("default float result is ETF-portable")
    }

    let mut harness = Harness::new();
    harness
        .load_fixture(FIXTURE)
        .expect("map_ops_test fixture must load");
    let mut actual = float_expression_cases()
        .into_iter()
        .map(|(argument, _)| run(&mut harness, "float_result", &[argument]))
        .collect::<Vec<_>>();
    let compound = compound_non_integer();
    actual.push(run(
        &mut harness,
        "float_result",
        &[etf_power_of_two(1024, false)],
    ));
    actual.push(run(
        &mut harness,
        "float_result",
        &[etf_power_of_two(1024, true)],
    ));
    actual.push(run(&mut harness, "float_result", &[etf_atom("not_number")]));
    actual.push(run(
        &mut harness,
        "float_result",
        std::slice::from_ref(&compound),
    ));
    actual.push(run(
        &mut harness,
        "float_guard",
        &[
            etf_float_limb_rounding_integer(false),
            etf_float(f64::from_bits(0x4730_0000_0000_0000)),
        ],
    ));
    actual.push(run(
        &mut harness,
        "float_guard",
        &[etf_float(-0.0), etf_float(-0.0)],
    ));
    actual.push(run(
        &mut harness,
        "float_guard",
        &[etf_power_of_two(1024, false), etf_float(0.0)],
    ));
    actual.push(run(
        &mut harness,
        "float_guard",
        &[compound, etf_float(0.0)],
    ));
    assert_ok_float_bits(&actual[1], -0.0, "default float(-0.0)");

    let expected = expected_float_rows();
    assert_eq!(etf_list(actual), expected);
    let Some(pinned) = run_float_pinned_otp() else {
        eprintln!("pinned OTP unavailable; float oracle excluded precisely");
        return;
    };
    assert_ok_float_bits(&etf_list_rows(&pinned)[1], -0.0, "pinned OTP float(-0.0)");
    assert_eq!(pinned, expected);
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
#[test]
fn default_floor_matches_pinned_otp_for_numbers_badarg_and_guards() {
    fn to_dream(value: &EtfTerm) -> Term {
        dreamvm_etf::etf_to_dream_unindexed(value).expect("floor argument is a DREAM term")
    }

    fn run(harness: &mut Harness, function: &str, args: &[EtfTerm]) -> EtfTerm {
        let args = args.iter().map(to_dream).collect::<Vec<_>>();
        let value = run_default(harness, FIXTURE, function, &args);
        dreamvm_etf::dream_to_etf(&value).expect("default floor result is ETF-portable")
    }

    let mut harness = Harness::new();
    harness
        .load_fixture(FIXTURE)
        .expect("map_ops_test fixture must load");
    let mut actual = floor_expression_cases()
        .into_iter()
        .map(|(argument, _)| run(&mut harness, "floor_result", &[argument]))
        .collect::<Vec<_>>();
    let invalid = compound_non_integer();
    actual.push(run(
        &mut harness,
        "floor_result",
        std::slice::from_ref(&invalid),
    ));
    actual.push(run(
        &mut harness,
        "floor_guard",
        &[etf_float(-1.5), etf_integer(-2)],
    ));
    actual.push(run(
        &mut harness,
        "floor_guard",
        &[etf_power_of_two(100, false), etf_power_of_two(100, false)],
    ));
    actual.push(run(
        &mut harness,
        "floor_guard",
        &[etf_float(-0.500_000_000_000_000_1), etf_integer(-1)],
    ));
    actual.push(run(
        &mut harness,
        "floor_guard",
        &[etf_float(1.5), etf_integer(2)],
    ));
    actual.push(run(&mut harness, "floor_guard", &[invalid, etf_integer(0)]));

    let expected = expected_floor_rows();
    assert_eq!(etf_list(actual), expected);
    let Some(pinned) = run_floor_pinned_otp() else {
        eprintln!("pinned OTP unavailable; floor oracle excluded precisely");
        return;
    };
    assert_eq!(pinned, expected);
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
#[test]
fn default_floor_preserves_maximum_bignum_identity() {
    fn to_dream(value: &EtfTerm) -> Term {
        dreamvm_etf::etf_to_dream_unindexed(value).expect("maximum floor argument is a DREAM term")
    }

    fn run(harness: &mut Harness, argument: EtfTerm) -> EtfTerm {
        let value = run_default(harness, FIXTURE, "floor_result", &[to_dream(&argument)]);
        dreamvm_etf::dream_to_etf(&value).expect("maximum floor result is ETF-portable")
    }

    let mut harness = Harness::new();
    harness
        .load_fixture(FIXTURE)
        .expect("map_ops_test fixture must load");
    let actual = etf_list(vec![
        run(&mut harness, etf_max_bignum(false)),
        run(&mut harness, etf_max_bignum(true)),
    ]);
    let expected = expected_floor_max_rows();
    assert_eq!(actual, expected);
    let Some(pinned) = run_floor_max_pinned_otp() else {
        eprintln!("pinned OTP unavailable; maximum-width floor oracle excluded precisely");
        return;
    };
    assert_eq!(pinned, expected);
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
#[test]
fn default_trunc_matches_pinned_otp_for_numbers_badarg_and_guards() {
    fn to_dream(value: &EtfTerm) -> Term {
        dreamvm_etf::etf_to_dream_unindexed(value).expect("trunc argument is a DREAM term")
    }

    fn run(harness: &mut Harness, function: &str, args: &[EtfTerm]) -> EtfTerm {
        let args = args.iter().map(to_dream).collect::<Vec<_>>();
        let value = run_default(harness, FIXTURE, function, &args);
        dreamvm_etf::dream_to_etf(&value).expect("default trunc result is ETF-portable")
    }

    let mut harness = Harness::new();
    harness
        .load_fixture(FIXTURE)
        .expect("map_ops_test fixture must load");
    let mut actual = trunc_expression_cases()
        .into_iter()
        .map(|(argument, _)| run(&mut harness, "trunc_result", &[argument]))
        .collect::<Vec<_>>();
    let invalid = compound_non_integer();
    actual.push(run(
        &mut harness,
        "trunc_result",
        std::slice::from_ref(&invalid),
    ));
    actual.push(run(
        &mut harness,
        "trunc_guard",
        &[etf_float(-1.5), etf_integer(-1)],
    ));
    actual.push(run(
        &mut harness,
        "trunc_guard",
        &[etf_power_of_two(100, false), etf_power_of_two(100, false)],
    ));
    actual.push(run(
        &mut harness,
        "trunc_guard",
        &[etf_float(0.999_999_999_999_999_9), etf_integer(0)],
    ));
    actual.push(run(
        &mut harness,
        "trunc_guard",
        &[etf_float(-1.5), etf_integer(-2)],
    ));
    actual.push(run(&mut harness, "trunc_guard", &[invalid, etf_integer(0)]));

    let expected = expected_trunc_rows();
    assert_eq!(etf_list(actual), expected);
    let Some(pinned) = run_trunc_pinned_otp() else {
        eprintln!("pinned OTP unavailable; trunc oracle excluded precisely");
        return;
    };
    assert_eq!(pinned, expected);
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
#[test]
fn default_trunc_preserves_maximum_bignum_identity() {
    fn to_dream(value: &EtfTerm) -> Term {
        dreamvm_etf::etf_to_dream_unindexed(value).expect("maximum trunc argument is a DREAM term")
    }

    fn run(harness: &mut Harness, argument: EtfTerm) -> EtfTerm {
        let value = run_default(harness, FIXTURE, "trunc_result", &[to_dream(&argument)]);
        dreamvm_etf::dream_to_etf(&value).expect("maximum trunc result is ETF-portable")
    }

    let mut harness = Harness::new();
    harness
        .load_fixture(FIXTURE)
        .expect("map_ops_test fixture must load");
    let actual = etf_list(vec![
        run(&mut harness, etf_max_bignum(false)),
        run(&mut harness, etf_max_bignum(true)),
    ]);
    let expected = expected_trunc_max_rows();
    assert_eq!(actual, expected);
    let Some(pinned) = run_trunc_max_pinned_otp() else {
        eprintln!("pinned OTP unavailable; maximum-width trunc oracle excluded precisely");
        return;
    };
    assert_eq!(pinned, expected);
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
#[test]
fn default_round_matches_pinned_otp_for_numbers_badarg_and_guards() {
    fn to_dream(value: &EtfTerm) -> Term {
        dreamvm_etf::etf_to_dream_unindexed(value).expect("round argument is a DREAM term")
    }

    fn run(harness: &mut Harness, function: &str, args: &[EtfTerm]) -> EtfTerm {
        let args = args.iter().map(to_dream).collect::<Vec<_>>();
        let value = run_default(harness, FIXTURE, function, &args);
        dreamvm_etf::dream_to_etf(&value).expect("default round result is ETF-portable")
    }

    let mut harness = Harness::new();
    harness
        .load_fixture(FIXTURE)
        .expect("map_ops_test fixture must load");
    let mut actual = round_expression_cases()
        .into_iter()
        .map(|(argument, _)| run(&mut harness, "round_result", &[argument]))
        .collect::<Vec<_>>();
    let invalid = compound_non_integer();
    actual.push(run(
        &mut harness,
        "round_result",
        std::slice::from_ref(&invalid),
    ));
    actual.push(run(
        &mut harness,
        "round_guard",
        &[etf_float(-1.5), etf_integer(-2)],
    ));
    actual.push(run(
        &mut harness,
        "round_guard",
        &[etf_power_of_two(100, false), etf_power_of_two(100, false)],
    ));
    actual.push(run(&mut harness, "round_guard", &[invalid, etf_integer(0)]));

    let expected = expected_round_rows();
    assert_eq!(etf_list(actual), expected);
    let Some(pinned) = run_round_pinned_otp() else {
        eprintln!("pinned OTP unavailable; round oracle excluded precisely");
        return;
    };
    assert_eq!(pinned, expected);
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
#[test]
fn default_round_preserves_maximum_bignum_identity() {
    fn to_dream(value: &EtfTerm) -> Term {
        dreamvm_etf::etf_to_dream_unindexed(value).expect("maximum round argument is a DREAM term")
    }

    fn run(harness: &mut Harness, argument: EtfTerm) -> EtfTerm {
        let value = run_default(harness, FIXTURE, "round_result", &[to_dream(&argument)]);
        dreamvm_etf::dream_to_etf(&value).expect("maximum round result is ETF-portable")
    }

    let mut harness = Harness::new();
    harness
        .load_fixture(FIXTURE)
        .expect("map_ops_test fixture must load");
    let actual = etf_list(vec![
        run(&mut harness, etf_max_bignum(false)),
        run(&mut harness, etf_max_bignum(true)),
    ]);
    let expected = expected_round_max_rows();
    assert_eq!(actual, expected);
    let Some(pinned) = run_round_max_pinned_otp() else {
        eprintln!("pinned OTP unavailable; maximum-width round oracle excluded precisely");
        return;
    };
    assert_eq!(pinned, expected);
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
#[test]
fn default_unary_minus_matches_pinned_otp_for_numeric_badarith_and_guards() {
    fn to_dream(value: &EtfTerm) -> Term {
        dreamvm_etf::etf_to_dream_unindexed(value).expect("unary minus argument is a DREAM term")
    }

    fn run(harness: &mut Harness, function: &str, args: &[EtfTerm]) -> EtfTerm {
        let args = args.iter().map(to_dream).collect::<Vec<_>>();
        let value = run_default(harness, FIXTURE, function, &args);
        dreamvm_etf::dream_to_etf(&value).expect("default unary minus result is ETF-portable")
    }

    let mut harness = Harness::new();
    harness
        .load_fixture(FIXTURE)
        .expect("map_ops_test fixture must load");
    let mut actual = neg_expression_cases()
        .into_iter()
        .map(|(argument, _)| run(&mut harness, "neg_result", &[argument]))
        .collect::<Vec<_>>();
    assert_eq!(
        actual.get(13),
        Some(&etf_ok(etf_float(-0.0))),
        "unary minus must flip positive zero's IEEE sign bit",
    );
    assert_eq!(
        actual.get(14),
        Some(&etf_ok(etf_float(0.0))),
        "unary minus must clear negative zero's IEEE sign bit",
    );
    let invalid = compound_non_integer();
    actual.push(run(
        &mut harness,
        "neg_result",
        std::slice::from_ref(&invalid),
    ));
    actual.push(run(
        &mut harness,
        "neg_guard",
        &[etf_power_of_two(100, true), etf_power_of_two(100, false)],
    ));
    actual.push(run(&mut harness, "neg_guard", &[invalid, etf_integer(0)]));

    let expected = expected_neg_rows();
    assert_eq!(etf_list(actual), expected);
    let Some(pinned) = run_neg_pinned_otp() else {
        eprintln!("pinned OTP unavailable; unary minus oracle excluded precisely");
        return;
    };
    assert_eq!(pinned, expected);
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
#[test]
fn default_unary_minus_matches_pinned_otp_at_the_maximum_bignum_boundary() {
    fn to_dream(value: &EtfTerm) -> Term {
        dreamvm_etf::etf_to_dream_unindexed(value)
            .expect("maximum unary minus argument is a DREAM term")
    }

    fn run(harness: &mut Harness, argument: EtfTerm) -> EtfTerm {
        let value = run_default(harness, FIXTURE, "neg_result", &[to_dream(&argument)]);
        dreamvm_etf::dream_to_etf(&value).expect("maximum unary minus result is ETF-portable")
    }

    let mut harness = Harness::new();
    harness
        .load_fixture(FIXTURE)
        .expect("map_ops_test fixture must load");
    let actual = etf_list(vec![
        run(&mut harness, etf_max_bignum(false)),
        run(&mut harness, etf_max_bignum(true)),
    ]);
    let expected = expected_neg_max_rows();
    assert_eq!(actual, expected);
    let Some(pinned) = run_neg_max_pinned_otp() else {
        eprintln!("pinned OTP unavailable; maximum-width unary minus oracle excluded precisely");
        return;
    };
    assert_eq!(pinned, expected);
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
#[test]
fn default_bnot_matches_pinned_otp_for_signed_bignums_badarith_and_guards() {
    fn to_dream(value: &EtfTerm) -> Term {
        dreamvm_etf::etf_to_dream_unindexed(value).expect("bnot argument is a DREAM term")
    }

    fn run(harness: &mut Harness, function: &str, args: &[EtfTerm]) -> EtfTerm {
        let args = args.iter().map(to_dream).collect::<Vec<_>>();
        let value = run_default(harness, FIXTURE, function, &args);
        dreamvm_etf::dream_to_etf(&value).expect("default bnot result is ETF-portable")
    }

    let mut harness = Harness::new();
    harness
        .load_fixture(FIXTURE)
        .expect("map_ops_test fixture must load");
    let mut actual = bnot_expression_cases()
        .into_iter()
        .map(|(argument, _)| run(&mut harness, "bnot_result", &[argument]))
        .collect::<Vec<_>>();
    let invalid = compound_non_integer();
    actual.push(run(
        &mut harness,
        "bnot_result",
        std::slice::from_ref(&invalid),
    ));
    actual.push(run(&mut harness, "bnot_result", &[etf_float(1.0)]));
    actual.push(run(
        &mut harness,
        "bnot_guard",
        &[etf_power_of_two(100, true), etf_power_of_two_minus_one(100)],
    ));
    actual.push(run(&mut harness, "bnot_guard", &[invalid, etf_integer(0)]));

    let expected = expected_bnot_rows();
    assert_eq!(etf_list(actual), expected);
    let Some(pinned) = run_bnot_pinned_otp() else {
        eprintln!("pinned OTP unavailable; bnot oracle excluded precisely");
        return;
    };
    assert_eq!(pinned, expected);
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
#[test]
fn default_bnot_matches_pinned_otp_at_the_maximum_bignum_boundary() {
    fn to_dream(value: &EtfTerm) -> Term {
        dreamvm_etf::etf_to_dream_unindexed(value).expect("maximum bnot argument is a DREAM term")
    }

    fn run(harness: &mut Harness, function: &str, args: &[EtfTerm]) -> EtfTerm {
        let args = args.iter().map(to_dream).collect::<Vec<_>>();
        let value = run_default(harness, FIXTURE, function, &args);
        dreamvm_etf::dream_to_etf(&value).expect("maximum bnot result is ETF-portable")
    }

    let mut harness = Harness::new();
    harness
        .load_fixture(FIXTURE)
        .expect("map_ops_test fixture must load");
    let max = etf_max_bignum(false);
    let actual = etf_list(vec![
        run(&mut harness, "bnot_max_result", std::slice::from_ref(&max)),
        run(&mut harness, "bnot_max_result", &[etf_max_bignum(true)]),
        run(&mut harness, "bnot_guard", &[max, etf_integer(0)]),
    ]);
    let expected = expected_bnot_max_rows();
    assert_eq!(actual, expected);
    let Some(pinned) = run_bnot_max_pinned_otp() else {
        eprintln!("pinned OTP unavailable; maximum-width bnot oracle excluded precisely");
        return;
    };
    assert_eq!(pinned, expected);
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
#[test]
fn default_band_matches_pinned_otp_for_signed_bignums_badarith_and_guards() {
    fn to_dream(value: &EtfTerm) -> Term {
        dreamvm_etf::etf_to_dream_unindexed(value).expect("band argument is a DREAM term")
    }

    fn run(harness: &mut Harness, function: &str, args: &[EtfTerm]) -> EtfTerm {
        let args = args.iter().map(to_dream).collect::<Vec<_>>();
        let value = run_default(harness, FIXTURE, function, &args);
        dreamvm_etf::dream_to_etf(&value).expect("default band result is ETF-portable")
    }

    let mut harness = Harness::new();
    harness
        .load_fixture(FIXTURE)
        .expect("map_ops_test fixture must load");
    let mut actual = band_expression_cases()
        .into_iter()
        .map(|(left, right, _)| run(&mut harness, "band_result", &[left, right]))
        .collect::<Vec<_>>();
    let invalid = compound_non_integer();
    actual.push(run(
        &mut harness,
        "band_result",
        &[invalid.clone(), etf_integer(7)],
    ));
    actual.push(run(
        &mut harness,
        "band_result",
        &[etf_integer(7), invalid.clone()],
    ));
    actual.push(run(
        &mut harness,
        "band_result",
        &[
            EtfTerm::Float(erly_etf::EtfFloat::try_from(1.0).expect("finite fixture float")),
            etf_integer(7),
        ],
    ));
    actual.push(run(
        &mut harness,
        "band_guard",
        &[
            etf_power_of_two(100, true),
            etf_power_of_two_plus_low(100, 255),
            etf_power_of_two(100, false),
        ],
    ));
    actual.push(run(
        &mut harness,
        "band_guard",
        &[invalid, etf_integer(7), etf_integer(0)],
    ));

    let expected = etf_list(expected_band_rows());
    assert_eq!(etf_list(actual), expected);
    let Some(pinned) = run_band_pinned_otp() else {
        eprintln!("pinned OTP unavailable; band oracle excluded precisely");
        return;
    };
    assert_eq!(pinned, expected);
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
#[test]
fn default_bor_matches_pinned_otp_for_signed_bignums_badarith_and_guards() {
    fn to_dream(value: &EtfTerm) -> Term {
        dreamvm_etf::etf_to_dream_unindexed(value).expect("bor argument is a DREAM term")
    }

    fn run(harness: &mut Harness, function: &str, args: &[EtfTerm]) -> EtfTerm {
        let args = args.iter().map(to_dream).collect::<Vec<_>>();
        let value = run_default(harness, FIXTURE, function, &args);
        dreamvm_etf::dream_to_etf(&value).expect("default bor result is ETF-portable")
    }

    let mut harness = Harness::new();
    harness
        .load_fixture(FIXTURE)
        .expect("map_ops_test fixture must load");
    let mut actual = bor_expression_cases()
        .into_iter()
        .map(|(left, right, _)| run(&mut harness, "bor_result", &[left, right]))
        .collect::<Vec<_>>();
    let invalid = compound_non_integer();
    let float = etf_float(1.0);
    actual.push(run(
        &mut harness,
        "bor_result",
        &[invalid.clone(), etf_integer(7)],
    ));
    actual.push(run(
        &mut harness,
        "bor_result",
        &[etf_integer(7), invalid.clone()],
    ));
    actual.push(run(
        &mut harness,
        "bor_result",
        &[float.clone(), etf_integer(7)],
    ));
    actual.push(run(&mut harness, "bor_result", &[etf_integer(7), float]));
    actual.push(run(
        &mut harness,
        "bor_guard",
        &[
            etf_power_of_two(100, false),
            etf_integer(255),
            etf_power_of_two_plus_low(100, 255),
        ],
    ));
    actual.push(run(
        &mut harness,
        "bor_guard",
        &[invalid, etf_integer(7), etf_integer(0)],
    ));

    let expected = expected_bor_rows();
    assert_eq!(etf_list(actual), expected);
    let Some(pinned) = run_bor_pinned_otp() else {
        eprintln!("pinned OTP unavailable; bor oracle excluded precisely");
        return;
    };
    assert_eq!(pinned, expected);
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
#[test]
fn default_bor_matches_pinned_otp_at_the_maximum_bignum_boundary() {
    fn to_dream(value: &EtfTerm) -> Term {
        dreamvm_etf::etf_to_dream_unindexed(value).expect("maximum bor argument is a DREAM term")
    }

    fn run(harness: &mut Harness, left: EtfTerm, right: EtfTerm) -> EtfTerm {
        let value = run_default(
            harness,
            FIXTURE,
            "bor_result",
            &[to_dream(&left), to_dream(&right)],
        );
        dreamvm_etf::dream_to_etf(&value).expect("maximum bor result is ETF-portable")
    }

    let mut harness = Harness::new();
    harness
        .load_fixture(FIXTURE)
        .expect("map_ops_test fixture must load");
    let actual = etf_list(vec![
        run(&mut harness, etf_max_bignum(false), etf_integer(0)),
        run(&mut harness, etf_max_bignum(true), etf_integer(0)),
        run(&mut harness, etf_max_bignum(false), etf_integer(-1)),
    ]);
    let expected = expected_bor_max_rows();
    assert_eq!(actual, expected);
    let Some(pinned) = run_bor_max_pinned_otp() else {
        eprintln!("pinned OTP unavailable; maximum-width bor oracle excluded precisely");
        return;
    };
    assert_eq!(pinned, expected);
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
#[test]
fn default_bsl_matches_pinned_otp_for_signed_boxed_badarith_and_guards() {
    fn to_dream(value: &EtfTerm) -> Term {
        dreamvm_etf::etf_to_dream_unindexed(value).expect("bsl argument is a DREAM term")
    }

    fn run(harness: &mut Harness, function: &str, args: &[EtfTerm]) -> EtfTerm {
        let args = args.iter().map(to_dream).collect::<Vec<_>>();
        let value = run_default(harness, FIXTURE, function, &args);
        dreamvm_etf::dream_to_etf(&value).expect("default bsl result is ETF-portable")
    }

    let mut harness = Harness::new();
    harness
        .load_fixture(FIXTURE)
        .expect("map_ops_test fixture must load");
    let mut actual = bsl_expression_cases()
        .into_iter()
        .map(|(left, right, _)| run(&mut harness, "bsl_result", &[left, right]))
        .collect::<Vec<_>>();
    let huge_positive = etf_power_of_two(100, false);
    let otp_boxed = etf_power_of_two(59, false);
    let invalid = compound_non_integer();
    let float = etf_float(1.0);
    actual.push(run(
        &mut harness,
        "bsl_result",
        &[etf_integer(1), otp_boxed],
    ));
    actual.push(run(
        &mut harness,
        "bsl_result",
        &[etf_integer(1), huge_positive.clone()],
    ));
    actual.push(run(
        &mut harness,
        "bsl_result",
        &[invalid.clone(), huge_positive],
    ));
    actual.push(run(
        &mut harness,
        "bsl_result",
        &[invalid.clone(), etf_integer(7)],
    ));
    actual.push(run(
        &mut harness,
        "bsl_result",
        &[etf_integer(7), invalid.clone()],
    ));
    actual.push(run(
        &mut harness,
        "bsl_result",
        &[float.clone(), etf_integer(7)],
    ));
    actual.push(run(&mut harness, "bsl_result", &[etf_integer(7), float]));
    actual.push(run(
        &mut harness,
        "bsl_guard",
        &[
            etf_power_of_two(100, true),
            etf_integer(-50),
            etf_power_of_two(50, true),
        ],
    ));
    actual.push(run(
        &mut harness,
        "bsl_guard",
        &[invalid, etf_integer(7), etf_integer(0)],
    ));
    actual.push(run(
        &mut harness,
        "bsl_guard",
        &[
            etf_integer(1),
            etf_integer(OTP_MAX_BIGNUM_BITS as i32),
            etf_integer(0),
        ],
    ));

    let expected = expected_bsl_rows();
    assert_eq!(etf_list(actual), expected);
    let Some(pinned) = run_bsl_pinned_otp() else {
        eprintln!("pinned OTP unavailable; bsl oracle excluded precisely");
        return;
    };
    assert_eq!(pinned, expected);
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
#[test]
fn default_bsl_rejects_results_beyond_the_otp_bignum_width() {
    fn to_dream(value: &EtfTerm) -> Term {
        dreamvm_etf::etf_to_dream_unindexed(value)
            .expect("bsl width-limit argument is a DREAM term")
    }

    fn run(harness: &mut Harness, left: EtfTerm, right: EtfTerm) -> EtfTerm {
        let value = run_default(
            harness,
            FIXTURE,
            "bsl_max_result",
            &[to_dream(&left), to_dream(&right)],
        );
        dreamvm_etf::dream_to_etf(&value).expect("bsl width-limit result is ETF-portable")
    }

    let mut harness = Harness::new();
    harness
        .load_fixture(FIXTURE)
        .expect("map_ops_test fixture must load");
    let actual = etf_list(vec![
        run(
            &mut harness,
            etf_integer(1),
            etf_integer(OTP_MAX_BIGNUM_BITS as i32),
        ),
        run(&mut harness, etf_max_bignum(false), etf_integer(1)),
        run(
            &mut harness,
            etf_integer(3),
            etf_integer((OTP_MAX_BIGNUM_BITS - 1) as i32),
        ),
    ]);
    let expected = expected_bsl_width_limit_rows();
    assert_eq!(actual, expected);
    let Some(pinned) = run_bsl_width_limit_pinned_otp() else {
        eprintln!("pinned OTP unavailable; bsl width-limit oracle excluded precisely");
        return;
    };
    assert_eq!(pinned, expected);
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
#[test]
fn default_bsl_matches_pinned_otp_at_the_maximum_bignum_boundary() {
    fn to_dream(value: &EtfTerm) -> Term {
        dreamvm_etf::etf_to_dream_unindexed(value)
            .expect("maximum-width bsl argument is a DREAM term")
    }

    fn run(harness: &mut Harness, function: &str, args: &[EtfTerm]) -> EtfTerm {
        let args = args.iter().map(to_dream).collect::<Vec<_>>();
        let value = run_default(harness, FIXTURE, function, &args);
        dreamvm_etf::dream_to_etf(&value).expect("maximum-width bsl result is ETF-portable")
    }

    let mut harness = Harness::new();
    harness
        .load_fixture(FIXTURE)
        .expect("map_ops_test fixture must load");
    let max_count = etf_integer(OTP_MAX_BIGNUM_BITS as i32);
    let accepted_count = etf_integer((OTP_MAX_BIGNUM_BITS - 1) as i32);
    let actual = etf_list(vec![
        run(
            &mut harness,
            "bsl_result",
            &[etf_integer(1), accepted_count.clone()],
        ),
        run(
            &mut harness,
            "bsl_result",
            &[etf_max_bignum(false), etf_integer(0)],
        ),
        run(
            &mut harness,
            "bsl_result",
            &[etf_integer(-1), accepted_count],
        ),
        run(
            &mut harness,
            "bsl_max_result",
            &[etf_integer(-1), max_count.clone()],
        ),
        run(
            &mut harness,
            "bsl_guard",
            &[etf_integer(1), max_count, etf_integer(0)],
        ),
    ]);
    let expected = expected_bsl_max_rows();
    assert_eq!(actual, expected);
    let Some(pinned) = run_bsl_max_pinned_otp() else {
        eprintln!("pinned OTP unavailable; maximum-width bsl oracle excluded precisely");
        return;
    };
    assert_eq!(pinned, expected);
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
#[test]
fn default_bsr_matches_pinned_otp_for_signed_boxed_badarith_and_guards() {
    fn to_dream(value: &EtfTerm) -> Term {
        dreamvm_etf::etf_to_dream_unindexed(value).expect("bsr argument is a DREAM term")
    }

    fn run(harness: &mut Harness, function: &str, args: &[EtfTerm]) -> EtfTerm {
        let args = args.iter().map(to_dream).collect::<Vec<_>>();
        let value = run_default(harness, FIXTURE, function, &args);
        dreamvm_etf::dream_to_etf(&value).expect("default bsr result is ETF-portable")
    }

    let mut harness = Harness::new();
    harness
        .load_fixture(FIXTURE)
        .expect("map_ops_test fixture must load");
    let mut actual = bsr_expression_cases()
        .into_iter()
        .map(|(left, right, _)| run(&mut harness, "bsr_result", &[left, right]))
        .collect::<Vec<_>>();
    let huge_negative = etf_power_of_two(100, true);
    let otp_boxed_negative = etf_negative_power_of_two_plus_low(59, 1);
    let invalid = compound_non_integer();
    let float = etf_float(1.0);
    actual.push(run(
        &mut harness,
        "bsr_result",
        &[etf_integer(1), otp_boxed_negative.clone()],
    ));
    actual.push(run(
        &mut harness,
        "bsr_result",
        &[etf_integer(1), huge_negative.clone()],
    ));
    actual.push(run(
        &mut harness,
        "bsr_result",
        &[invalid.clone(), otp_boxed_negative],
    ));
    actual.push(run(
        &mut harness,
        "bsr_result",
        &[etf_integer(7), invalid.clone()],
    ));
    actual.push(run(
        &mut harness,
        "bsr_result",
        &[float.clone(), etf_integer(7)],
    ));
    actual.push(run(&mut harness, "bsr_result", &[etf_integer(7), float]));
    actual.push(run(
        &mut harness,
        "bsr_guard",
        &[
            etf_power_of_two(100, true),
            etf_integer(50),
            etf_power_of_two(50, true),
        ],
    ));
    actual.push(run(
        &mut harness,
        "bsr_guard",
        &[invalid, etf_integer(7), etf_integer(0)],
    ));
    actual.push(run(
        &mut harness,
        "bsr_guard",
        &[etf_integer(1), huge_negative, etf_integer(0)],
    ));

    let expected = expected_bsr_rows();
    assert_eq!(etf_list(actual), expected);
    let Some(pinned) = run_bsr_pinned_otp() else {
        eprintln!("pinned OTP unavailable; bsr oracle excluded precisely");
        return;
    };
    assert_eq!(pinned, expected);
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
#[test]
fn default_bsr_matches_pinned_otp_at_the_maximum_bignum_boundary() {
    fn to_dream(value: &EtfTerm) -> Term {
        dreamvm_etf::etf_to_dream_unindexed(value)
            .expect("maximum-width bsr argument is a DREAM term")
    }

    fn run(harness: &mut Harness, function: &str, args: &[EtfTerm]) -> EtfTerm {
        let args = args.iter().map(to_dream).collect::<Vec<_>>();
        let value = run_default(harness, FIXTURE, function, &args);
        dreamvm_etf::dream_to_etf(&value).expect("maximum-width bsr result is ETF-portable")
    }

    let mut harness = Harness::new();
    harness
        .load_fixture(FIXTURE)
        .expect("map_ops_test fixture must load");
    let accepted_count = etf_integer(-((OTP_MAX_BIGNUM_BITS - 1) as i32));
    let actual = etf_list(vec![
        run(
            &mut harness,
            "bsr_result",
            &[etf_integer(1), accepted_count.clone()],
        ),
        run(
            &mut harness,
            "bsr_result",
            &[etf_integer(-1), accepted_count.clone()],
        ),
        run(
            &mut harness,
            "bsr_result",
            &[etf_max_bignum(false), etf_integer(0)],
        ),
        run(
            &mut harness,
            "bsr_max_result",
            &[etf_integer(1), etf_integer(-(OTP_MAX_BIGNUM_BITS as i32))],
        ),
        run(
            &mut harness,
            "bsr_max_result",
            &[etf_integer(3), accepted_count],
        ),
        run(
            &mut harness,
            "bsr_max_result",
            &[etf_max_bignum(false), etf_integer(-1)],
        ),
        run(
            &mut harness,
            "bsr_guard",
            &[
                etf_integer(1),
                etf_integer(-(OTP_MAX_BIGNUM_BITS as i32)),
                etf_integer(0),
            ],
        ),
    ]);
    let expected = expected_bsr_max_rows();
    assert_eq!(actual, expected);
    let Some(pinned) = run_bsr_max_pinned_otp() else {
        eprintln!("pinned OTP unavailable; maximum-width bsr oracle excluded precisely");
        return;
    };
    assert_eq!(pinned, expected);
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
#[test]
fn default_bxor_matches_pinned_otp_for_signed_bignums_badarith_and_guards() {
    fn to_dream(value: &EtfTerm) -> Term {
        dreamvm_etf::etf_to_dream_unindexed(value).expect("bxor argument is a DREAM term")
    }

    fn run(harness: &mut Harness, function: &str, args: &[EtfTerm]) -> EtfTerm {
        let args = args.iter().map(to_dream).collect::<Vec<_>>();
        let value = run_default(harness, FIXTURE, function, &args);
        dreamvm_etf::dream_to_etf(&value).expect("default bxor result is ETF-portable")
    }

    let mut harness = Harness::new();
    harness
        .load_fixture(FIXTURE)
        .expect("map_ops_test fixture must load");
    let mut actual = bxor_expression_cases()
        .into_iter()
        .map(|(left, right, _)| run(&mut harness, "bxor_result", &[left, right]))
        .collect::<Vec<_>>();
    let invalid = compound_non_integer();
    actual.push(run(
        &mut harness,
        "bxor_result",
        &[invalid.clone(), etf_integer(7)],
    ));
    actual.push(run(
        &mut harness,
        "bxor_result",
        &[etf_integer(7), invalid.clone()],
    ));
    actual.push(run(
        &mut harness,
        "bxor_result",
        &[
            EtfTerm::Float(erly_etf::EtfFloat::try_from(1.0).expect("finite fixture float")),
            etf_integer(7),
        ],
    ));
    actual.push(run(
        &mut harness,
        "bxor_guard",
        &[
            etf_power_of_two(100, true),
            etf_power_of_two(100, false),
            etf_power_of_two(101, true),
        ],
    ));
    actual.push(run(
        &mut harness,
        "bxor_guard",
        &[invalid, etf_integer(7), etf_integer(0)],
    ));

    let expected = etf_list(expected_bxor_rows());
    assert_eq!(etf_list(actual), expected);
    let Some(pinned) = run_bxor_pinned_otp() else {
        eprintln!("pinned OTP unavailable; bxor oracle excluded precisely");
        return;
    };
    assert_eq!(pinned, expected);
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
#[test]
fn default_bxor_matches_pinned_otp_at_the_maximum_bignum_boundary() {
    fn to_dream(value: &EtfTerm) -> Term {
        dreamvm_etf::etf_to_dream_unindexed(value).expect("maximum bxor argument is a DREAM term")
    }

    fn run(harness: &mut Harness, function: &str, args: &[EtfTerm]) -> EtfTerm {
        let args = args.iter().map(to_dream).collect::<Vec<_>>();
        let value = run_default(harness, FIXTURE, function, &args);
        dreamvm_etf::dream_to_etf(&value).expect("maximum bxor result is ETF-portable")
    }

    let mut harness = Harness::new();
    harness
        .load_fixture(FIXTURE)
        .expect("map_ops_test fixture must load");
    let actual = etf_list(vec![
        run(
            &mut harness,
            "bxor_max_result",
            &[etf_max_bignum(false), etf_integer(-1)],
        ),
        run(
            &mut harness,
            "bxor_result",
            &[etf_max_bignum(true), etf_integer(-1)],
        ),
        run(
            &mut harness,
            "bxor_guard",
            &[etf_max_bignum(false), etf_integer(-1), etf_integer(0)],
        ),
    ]);
    let expected = expected_bxor_max_rows();
    assert_eq!(actual, expected);
    let Some(pinned) = run_bxor_max_pinned_otp() else {
        eprintln!("pinned OTP unavailable; maximum-width bxor oracle excluded precisely");
        return;
    };
    assert_eq!(pinned, expected);
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
#[test]
fn default_div_matches_pinned_otp_for_signed_bignums_badarith_and_guards() {
    fn to_dream(value: &EtfTerm) -> Term {
        dreamvm_etf::etf_to_dream_unindexed(value).expect("div argument is a DREAM term")
    }

    fn run(harness: &mut Harness, function: &str, args: &[EtfTerm]) -> EtfTerm {
        let args = args.iter().map(to_dream).collect::<Vec<_>>();
        let value = run_default(harness, FIXTURE, function, &args);
        dreamvm_etf::dream_to_etf(&value).expect("default div result is ETF-portable")
    }

    let mut harness = Harness::new();
    harness
        .load_fixture(FIXTURE)
        .expect("map_ops_test fixture must load");
    let mut actual = div_expression_cases()
        .into_iter()
        .map(|(left, right, _)| run(&mut harness, "div_result", &[left, right]))
        .collect::<Vec<_>>();
    let invalid = compound_non_integer();
    let float = etf_float(1.0);
    actual.push(run(
        &mut harness,
        "div_result",
        &[invalid.clone(), etf_integer(2)],
    ));
    actual.push(run(
        &mut harness,
        "div_result",
        &[etf_integer(7), invalid.clone()],
    ));
    actual.push(run(
        &mut harness,
        "div_result",
        &[float.clone(), etf_integer(2)],
    ));
    actual.push(run(&mut harness, "div_result", &[etf_integer(7), float]));
    actual.push(run(
        &mut harness,
        "div_result",
        &[etf_integer(7), etf_integer(0)],
    ));
    actual.push(run(
        &mut harness,
        "div_guard",
        &[etf_integer(-7), etf_integer(2), etf_integer(-3)],
    ));
    actual.push(run(
        &mut harness,
        "div_guard",
        &[etf_integer(7), etf_integer(0), etf_integer(0)],
    ));
    actual.push(run(
        &mut harness,
        "div_guard",
        &[invalid, etf_integer(2), etf_integer(0)],
    ));

    let expected = expected_div_rows();
    assert_eq!(etf_list(actual), expected);
    let Some(pinned) = run_div_pinned_otp() else {
        eprintln!("pinned OTP unavailable; div oracle excluded precisely");
        return;
    };
    assert_eq!(pinned, expected);
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
#[test]
fn default_div_matches_pinned_otp_at_the_maximum_bignum_boundary() {
    fn to_dream(value: &EtfTerm) -> Term {
        dreamvm_etf::etf_to_dream_unindexed(value).expect("maximum div argument is a DREAM term")
    }

    fn run(harness: &mut Harness, function: &str, args: &[EtfTerm]) -> EtfTerm {
        let args = args.iter().map(to_dream).collect::<Vec<_>>();
        let value = run_default(harness, FIXTURE, function, &args);
        dreamvm_etf::dream_to_etf(&value).expect("maximum div result is ETF-portable")
    }

    let mut harness = Harness::new();
    harness
        .load_fixture(FIXTURE)
        .expect("map_ops_test fixture must load");
    let max = etf_max_bignum(false);
    let negative_max = etf_max_bignum(true);
    let actual = etf_list(vec![
        run(&mut harness, "div_result", &[max.clone(), etf_integer(1)]),
        run(&mut harness, "div_result", &[max.clone(), etf_integer(-1)]),
        run(
            &mut harness,
            "div_result",
            &[negative_max.clone(), etf_integer(1)],
        ),
        run(&mut harness, "div_result", &[negative_max, etf_integer(-1)]),
        run(&mut harness, "div_result", &[max.clone(), max.clone()]),
        run(&mut harness, "div_max_result", &[max, etf_integer(0)]),
    ]);
    let expected = expected_div_max_rows();
    assert_eq!(actual, expected);
    let Some(pinned) = run_div_max_pinned_otp() else {
        eprintln!("pinned OTP unavailable; maximum-width div oracle excluded precisely");
        return;
    };
    assert_eq!(pinned, expected);
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
#[test]
fn default_rem_matches_pinned_otp_for_signed_bignums_badarith_and_guards() {
    fn to_dream(value: &EtfTerm) -> Term {
        dreamvm_etf::etf_to_dream_unindexed(value).expect("rem argument is a DREAM term")
    }

    fn run(harness: &mut Harness, function: &str, args: &[EtfTerm]) -> EtfTerm {
        let args = args.iter().map(to_dream).collect::<Vec<_>>();
        let value = run_default(harness, FIXTURE, function, &args);
        dreamvm_etf::dream_to_etf(&value).expect("default rem result is ETF-portable")
    }

    let mut harness = Harness::new();
    harness
        .load_fixture(FIXTURE)
        .expect("map_ops_test fixture must load");
    let mut actual = rem_expression_cases()
        .into_iter()
        .map(|(left, right, _)| run(&mut harness, "rem_result", &[left, right]))
        .collect::<Vec<_>>();
    let invalid = compound_non_integer();
    let float = etf_float(1.0);
    actual.push(run(
        &mut harness,
        "rem_result",
        &[invalid.clone(), etf_integer(2)],
    ));
    actual.push(run(
        &mut harness,
        "rem_result",
        &[etf_integer(7), invalid.clone()],
    ));
    actual.push(run(
        &mut harness,
        "rem_result",
        &[float.clone(), etf_integer(2)],
    ));
    actual.push(run(&mut harness, "rem_result", &[etf_integer(7), float]));
    actual.push(run(
        &mut harness,
        "rem_result",
        &[invalid.clone(), etf_integer(0)],
    ));
    actual.push(run(
        &mut harness,
        "rem_result",
        &[etf_power_of_two(200, false), etf_integer(0)],
    ));
    actual.push(run(
        &mut harness,
        "rem_guard",
        &[etf_integer(-7), etf_integer(3), etf_integer(-1)],
    ));
    actual.push(run(
        &mut harness,
        "rem_guard",
        &[etf_integer(7), etf_integer(0), etf_integer(0)],
    ));
    actual.push(run(
        &mut harness,
        "rem_guard",
        &[invalid, etf_integer(2), etf_integer(0)],
    ));

    let expected = expected_rem_rows();
    assert_eq!(etf_list(actual), expected);
    let Some(pinned) = run_rem_pinned_otp() else {
        eprintln!("pinned OTP unavailable; rem oracle excluded precisely");
        return;
    };
    assert_eq!(pinned, expected);
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
#[test]
fn default_rem_matches_pinned_otp_at_the_maximum_bignum_boundary() {
    fn to_dream(value: &EtfTerm) -> Term {
        dreamvm_etf::etf_to_dream_unindexed(value).expect("maximum rem argument is a DREAM term")
    }

    fn run(harness: &mut Harness, function: &str, args: &[EtfTerm]) -> EtfTerm {
        let args = args.iter().map(to_dream).collect::<Vec<_>>();
        let value = run_default(harness, FIXTURE, function, &args);
        dreamvm_etf::dream_to_etf(&value).expect("maximum rem result is ETF-portable")
    }

    let mut harness = Harness::new();
    harness
        .load_fixture(FIXTURE)
        .expect("map_ops_test fixture must load");
    let max = etf_max_bignum(false);
    let negative_max = etf_max_bignum(true);
    let max_minus_one = etf_max_bignum_minus_one();
    let actual = etf_list(vec![
        run(&mut harness, "rem_result", &[max.clone(), etf_integer(1)]),
        run(&mut harness, "rem_result", &[max.clone(), etf_integer(-1)]),
        run(
            &mut harness,
            "rem_result",
            &[negative_max.clone(), etf_integer(1)],
        ),
        run(
            &mut harness,
            "rem_result",
            &[negative_max.clone(), etf_integer(-1)],
        ),
        run(
            &mut harness,
            "rem_result",
            &[max.clone(), max_minus_one.clone()],
        ),
        run(&mut harness, "rem_result", &[negative_max, max_minus_one]),
        run(&mut harness, "rem_result", &[max.clone(), max.clone()]),
        run(&mut harness, "rem_max_result", &[max, etf_integer(0)]),
    ]);
    let expected = expected_rem_max_rows();
    assert_eq!(actual, expected);
    let Some(pinned) = run_rem_max_pinned_otp() else {
        eprintln!("pinned OTP unavailable; maximum-width rem oracle excluded precisely");
        return;
    };
    assert_eq!(pinned, expected);
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
#[test]
fn default_is_map_key_matches_pinned_otp_for_exact_keys_badmap_and_guards() {
    fn to_dream(value: &EtfTerm) -> Term {
        dreamvm_etf::etf_to_dream_unindexed(value).expect("is_map_key argument is a DREAM term")
    }

    fn run(harness: &mut Harness, function: &str, args: &[EtfTerm]) -> EtfTerm {
        let args = args.iter().map(to_dream).collect::<Vec<_>>();
        let value = run_default(harness, FIXTURE, function, &args);
        dreamvm_etf::dream_to_etf(&value).expect("default is_map_key result is ETF-portable")
    }

    let mut harness = Harness::new();
    harness
        .load_fixture(FIXTURE)
        .expect("map_ops_test fixture must load");
    let mut actual = is_map_key_expression_cases()
        .into_iter()
        .map(|(key, map, _)| run(&mut harness, "is_map_key_result", &[key, map]))
        .collect::<Vec<_>>();
    let compound = compound_non_integer();
    let nonmap = compound_non_map_term();
    actual.push(run(
        &mut harness,
        "is_map_key_result",
        &[compound.clone(), nonmap.clone()],
    ));
    actual.push(run(
        &mut harness,
        "is_map_key_guard",
        &[compound.clone(), is_map_key_compound_map()],
    ));
    actual.push(run(
        &mut harness,
        "is_map_key_guard",
        &[etf_integer(99), is_map_key_hamt_map()],
    ));
    actual.push(run(&mut harness, "is_map_key_guard", &[compound, nonmap]));

    let expected = expected_is_map_key_rows();
    assert_eq!(etf_list(actual), expected);
    let Some(pinned) = run_is_map_key_pinned_otp() else {
        eprintln!("pinned OTP unavailable; is_map_key oracle excluded precisely");
        return;
    };
    assert_eq!(pinned, expected);
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
#[test]
fn default_map_get_matches_pinned_otp_for_exact_values_badkey_badmap_and_guards() {
    fn to_dream(value: &EtfTerm) -> Term {
        dreamvm_etf::etf_to_dream_unindexed(value).expect("map_get argument is a DREAM term")
    }

    fn run(harness: &mut Harness, function: &str, args: &[EtfTerm]) -> EtfTerm {
        let args = args.iter().map(to_dream).collect::<Vec<_>>();
        let value = run_default(harness, FIXTURE, function, &args);
        dreamvm_etf::dream_to_etf(&value).expect("default map_get result is ETF-portable")
    }

    let mut harness = Harness::new();
    harness
        .load_fixture(FIXTURE)
        .expect("map_ops_test fixture must load");
    let mut actual = map_get_success_cases()
        .into_iter()
        .map(|(key, map, _)| run(&mut harness, "map_get_result", &[key, map]))
        .collect::<Vec<_>>();
    actual.extend(
        map_get_missing_cases()
            .into_iter()
            .map(|(key, map)| run(&mut harness, "map_get_result", &[key, map])),
    );
    let compound = compound_non_integer();
    let nonmap = compound_non_map_term();
    actual.push(run(
        &mut harness,
        "map_get_result",
        &[compound.clone(), nonmap.clone()],
    ));
    actual.push(run(
        &mut harness,
        "map_get_guard",
        &[
            compound.clone(),
            EtfTerm::Map(vec![(compound.clone(), map_get_compound_value())]),
            map_get_compound_value(),
        ],
    ));
    actual.push(run(
        &mut harness,
        "map_get_guard",
        &[etf_integer(99), is_map_key_hamt_map(), etf_atom("missing")],
    ));
    actual.push(run(
        &mut harness,
        "map_get_guard",
        &[compound, nonmap, etf_atom("missing")],
    ));

    let expected = expected_map_get_rows();
    assert_eq!(etf_list(actual), expected);
    let Some(pinned) = run_map_get_pinned_otp() else {
        eprintln!("pinned OTP unavailable; map_get oracle excluded precisely");
        return;
    };
    assert_eq!(pinned, expected);
}

#[test]
fn pinned_validator_rejects_invalid_multi_pair_aliases() {
    let Ok(otp) = dreamvm_test_toolchain::OtpInstallation::discover() else {
        eprintln!("pinned OTP unavailable; GetMapElements validator oracle excluded");
        return;
    };
    let erlc = otp.root().join("bin/erlc");
    let scratch =
        std::env::temp_dir().join(format!("dreamvm-get-map-validator-{}", std::process::id()));
    std::fs::create_dir_all(&scratch).expect("create validator scratch");
    let reject = |name: &str, assembly: &str, expected: &str| {
        let source = scratch.join(format!("{name}.S"));
        std::fs::write(&source, assembly).expect("write invalid GetMapElements assembly");
        let output = Command::new(&erlc)
            .args(["+deterministic", "-o"])
            .arg(&scratch)
            .arg(&source)
            .output()
            .expect("run pinned OTP validator");
        let diagnostics = format!(
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
        );
        assert!(!output.status.success(), "{name} unexpectedly validated");
        assert!(
            diagnostics.contains(expected),
            "unexpected {name} validator diagnostic: {diagnostics}"
        );
    };
    reject(
        "duplicate_get_map_destination",
        r#"{module, duplicate_get_map_destination}.
{exports, [{bad,1}]}.
{attributes, []}.
{labels, 3}.
{function, bad, 1, 2}.
  {label,1}.
    {func_info,{atom,duplicate_get_map_destination},{atom,bad},1}.
  {label,2}.
    {test,is_map,{f,3},[{x,0}]}.
    {get_map_elements,{f,3},{tr,{x,0},{t_map,any,any}},{list,[{atom,a},{x,1},{atom,b},{x,1}]}}.
    return.
  {label,3}.
    {badmatch,{x,0}}.
"#,
        "conflicting_destinations",
    );
    reject(
        "later_dynamic_key_alias",
        r#"{module, later_dynamic_key_alias}.
{exports, [{bad,2}]}.
{attributes, []}.
{labels, 3}.
{function, bad, 2, 2}.
  {label,1}.
    {func_info,{atom,later_dynamic_key_alias},{atom,bad},2}.
  {label,2}.
    {test,is_map,{f,3},[{x,0}]}.
    {get_map_elements,{f,3},{tr,{x,0},{t_map,any,any}},{list,[{atom,a},{x,1},{x,1},{x,2}]}}.
    return.
  {label,3}.
    {badmatch,{x,0}}.
"#,
        "literal_required",
    );
    std::fs::remove_dir_all(&scratch).expect("remove validator scratch");
}

#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Debug, PartialEq, Eq)]
enum Token {
    Small(i64),
    BigInt { negative: bool, limbs: Vec<u64> },
    Atom(String),
    BeginTuple(usize),
    End,
}

#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Default)]
struct TokenVisitor(Vec<Token>);

#[cfg(feature = "term-heap-kernel-migration")]
impl OwnedTermVisitor for TokenVisitor {
    type Error = &'static str;

    fn visit(&mut self, event: OwnedTermVisitEvent) -> Result<(), Self::Error> {
        let token = match event {
            OwnedTermVisitEvent::Small(value) => Token::Small(value),
            OwnedTermVisitEvent::BigInt { sign, limbs } => Token::BigInt {
                negative: sign == dreamvm_term::FragmentBigIntSign::Negative,
                limbs: limbs.into_vec(),
            },
            OwnedTermVisitEvent::Atom(value) => Token::Atom(value.as_str().to_owned()),
            OwnedTermVisitEvent::BeginTuple { arity } => Token::BeginTuple(arity),
            OwnedTermVisitEvent::End => Token::End,
            _ => return Err("unexpected selected get_map_elements result family"),
        };
        self.0.push(token);
        Ok(())
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn decode(value: OwnedTerm) -> Vec<Token> {
    let mut visitor = TokenVisitor::default();
    if value.visit_consuming(&mut visitor).is_err() {
        panic!("selected get_map_elements result has one portable shape");
    }
    visitor.0
}

fn function_body<'module>(
    module: &'module DreamModule,
    name: &str,
    arity: u32,
) -> &'module [Instruction] {
    let start = module
        .resolve_function(&Atom::known(name), arity)
        .unwrap_or_else(|| panic!("fixture must define {name}/{arity}"));
    let end = module.instructions[start..]
        .iter()
        .position(|instruction| matches!(instruction, Instruction::FuncInfo { .. }))
        .map_or(module.instructions.len(), |offset| start + offset);
    &module.instructions[start..end]
}

fn assert_is_record_fixture_routes(module: &DreamModule, bif_table: &BifTable) {
    let is_record_two = bif_table
        .resolve_bif(&Atom::known("erlang"), &Atom::known("is_record"), 2)
        .expect("erlang:is_record/2 provider");
    let is_record_three = bif_table
        .resolve_bif(&Atom::known("erlang"), &Atom::known("is_record"), 3)
        .expect("erlang:is_record/3 provider");
    assert!(
        function_body(module, "is_record_2_result", 2)
            .iter()
            .any(|instruction| matches!(
                instruction,
                Instruction::Bif2 { bif, fail, .. }
                    if *bif == is_record_two && *fail == dreamvm_ir::Label::NO_FAIL
            )),
        "is_record_2_result/2 must retain erl_eval's non-GC Bif2 value route",
    );
    assert!(
        function_body(module, "is_record_3_result", 3)
            .iter()
            .any(|instruction| matches!(
                instruction,
                Instruction::CallExt { arity: 3, dest }
                    if dest.arity == 3
                        && dest.bif_ref() == Some(is_record_three)
                        && module.atom(dest.module).is_some_and(|atom| atom.as_str() == "erlang")
                        && module.atom(dest.function).is_some_and(|atom| atom.as_str() == "is_record")
            )),
        "is_record_3_result/3 must retain erl_eval's CallExt3 value route",
    );
}

#[cfg(feature = "term-heap-kernel-migration")]
struct Scenario {
    scheduler: Scheduler,
    owner: Arc<dreamvm_code_server::ActivatedExecutionModule>,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl Scenario {
    fn new(fixture: &str) -> Self {
        let repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(fixture))
            .unwrap_or_else(|error| panic!("parse {fixture}.beam: {error}"));
        let bif_table = fixture_bif_table();
        let hd = bif_table
            .resolve_bif(&Atom::known("erlang"), &Atom::known("hd"), 1)
            .expect("selected hd/1 provider");
        let tl = bif_table
            .resolve_bif(&Atom::known("erlang"), &Atom::known("tl"), 1)
            .expect("selected tl/1 provider");
        let tuple_size = bif_table
            .resolve_bif(&Atom::known("erlang"), &Atom::known("tuple_size"), 1)
            .expect("selected tuple_size/1 provider");
        let not_bif = bif_table
            .resolve_bif(&Atom::known("erlang"), &Atom::known("not"), 1)
            .expect("selected not/1 provider");
        let and_bif = bif_table
            .resolve_bif(&Atom::known("erlang"), &Atom::known("and"), 2)
            .expect("selected and/2 provider");
        let or_bif = bif_table
            .resolve_bif(&Atom::known("erlang"), &Atom::known("or"), 2)
            .expect("selected or/2 provider");
        let is_list = bif_table
            .resolve_bif(&Atom::known("erlang"), &Atom::known("is_list"), 1)
            .expect("selected is_list/1 provider");
        let is_integer = bif_table
            .resolve_bif(&Atom::known("erlang"), &Atom::known("is_integer"), 1)
            .expect("selected is_integer/1 provider");
        let is_number = bif_table
            .resolve_bif(&Atom::known("erlang"), &Atom::known("is_number"), 1)
            .expect("selected is_number/1 provider");
        let is_tuple = bif_table
            .resolve_bif(&Atom::known("erlang"), &Atom::known("is_tuple"), 1)
            .expect("selected is_tuple/1 provider");
        let list_to_atom = bif_table
            .resolve_bif(&Atom::known("erlang"), &Atom::known("list_to_atom"), 1)
            .expect("selected list_to_atom/1 process provider");
        let list_to_atom_process = u32::try_from(
            bif_table
                .process_bif_index(list_to_atom)
                .expect("selected list_to_atom/1 process slot"),
        )
        .expect("selected process slot fits the lowered IR");
        let bit_size = bif_table
            .resolve_bif(&Atom::known("erlang"), &Atom::known("bit_size"), 1)
            .expect("selected bit_size/1 provider");
        let erlang_binary_part_2 = bif_table
            .resolve_bif(&Atom::known("erlang"), &Atom::known("binary_part"), 2)
            .expect("selected erlang:binary_part/2 provider");
        let erlang_binary_part_3 = bif_table
            .resolve_bif(&Atom::known("erlang"), &Atom::known("binary_part"), 3)
            .expect("selected erlang:binary_part/3 provider");
        let binary_part_2 = bif_table
            .resolve_bif(&Atom::known("binary"), &Atom::known("part"), 2)
            .expect("selected binary:part/2 provider");
        let binary_part_3 = bif_table
            .resolve_bif(&Atom::known("binary"), &Atom::known("part"), 3)
            .expect("selected binary:part/3 provider");
        let is_binary = bif_table
            .resolve_bif(&Atom::known("erlang"), &Atom::known("is_binary"), 1)
            .expect("selected is_binary/1 provider");
        let is_function_arity = bif_table
            .resolve_bif(&Atom::known("erlang"), &Atom::known("is_function"), 2)
            .expect("selected is_function/2 provider");
        let is_integer_range = bif_table
            .resolve_bif(&Atom::known("erlang"), &Atom::known("is_integer"), 3)
            .expect("selected is_integer/3 provider");
        let is_atom = bif_table
            .resolve_bif(&Atom::known("erlang"), &Atom::known("is_atom"), 1)
            .expect("selected is_atom/1 provider");
        let is_boolean = bif_table
            .resolve_bif(&Atom::known("erlang"), &Atom::known("is_boolean"), 1)
            .expect("selected is_boolean/1 provider");
        let abs = bif_table
            .resolve_bif(&Atom::known("erlang"), &Atom::known("abs"), 1)
            .expect("selected abs/1 provider");
        let float = bif_table
            .resolve_bif(&Atom::known("erlang"), &Atom::known("float"), 1)
            .expect("selected float/1 provider");
        let floor = bif_table
            .resolve_bif(&Atom::known("erlang"), &Atom::known("floor"), 1)
            .expect("selected floor/1 provider");
        let trunc = bif_table
            .resolve_bif(&Atom::known("erlang"), &Atom::known("trunc"), 1)
            .expect("selected trunc/1 provider");
        let round = bif_table
            .resolve_bif(&Atom::known("erlang"), &Atom::known("round"), 1)
            .expect("selected round/1 provider");
        let neg = bif_table
            .resolve_bif(&Atom::known("erlang"), &Atom::known("-"), 1)
            .expect("selected unary minus/1 provider");
        let bnot = bif_table
            .resolve_bif(&Atom::known("erlang"), &Atom::known("bnot"), 1)
            .expect("selected bnot/1 provider");
        let band = bif_table
            .resolve_bif(&Atom::known("erlang"), &Atom::known("band"), 2)
            .expect("selected band/2 provider");
        let bor = bif_table
            .resolve_bif(&Atom::known("erlang"), &Atom::known("bor"), 2)
            .expect("selected bor/2 provider");
        let bsl = bif_table
            .resolve_bif(&Atom::known("erlang"), &Atom::known("bsl"), 2)
            .expect("selected bsl/2 provider");
        let bsr = bif_table
            .resolve_bif(&Atom::known("erlang"), &Atom::known("bsr"), 2)
            .expect("selected bsr/2 provider");
        let bxor = bif_table
            .resolve_bif(&Atom::known("erlang"), &Atom::known("bxor"), 2)
            .expect("selected bxor/2 provider");
        let div = bif_table
            .resolve_bif(&Atom::known("erlang"), &Atom::known("div"), 2)
            .expect("selected div/2 provider");
        let rem = bif_table
            .resolve_bif(&Atom::known("erlang"), &Atom::known("rem"), 2)
            .expect("selected rem/2 provider");
        let is_map_key = bif_table
            .resolve_bif(&Atom::known("erlang"), &Atom::known("is_map_key"), 2)
            .expect("selected is_map_key/2 provider");
        let map_get = bif_table
            .resolve_bif(&Atom::known("erlang"), &Atom::known("map_get"), 2)
            .expect("selected map_get/2 provider");
        let module: DreamModule = lower(&repr, &bif_table).expect("lower map fixture");
        if fixture == FIXTURE {
            assert_is_record_fixture_routes(&module, &bif_table);
            assert!(
                function_body(&module, "hd_result", 1)
                    .iter()
                    .any(|instruction| matches!(
                        instruction,
                        Instruction::Bif1 { bif, fail, .. }
                            if *bif == hd && *fail == dreamvm_ir::Label::NO_FAIL
                    )),
                "hd_result/1 must retain its fixed Bif1 exception route",
            );
            assert!(
                function_body(&module, "hd_guard", 2)
                    .iter()
                    .any(|instruction| matches!(
                        instruction,
                        Instruction::Bif1 { bif, fail, .. }
                            if *bif == hd && *fail != dreamvm_ir::Label::NO_FAIL
                    )),
                "hd_guard/2 must retain its Bif1 fail-label route",
            );
            assert!(
                function_body(&module, "tl_result", 1)
                    .iter()
                    .any(|instruction| matches!(
                        instruction,
                        Instruction::Bif1 { bif, fail, .. }
                            if *bif == tl && *fail == dreamvm_ir::Label::NO_FAIL
                    )),
                "tl_result/1 must retain its fixed Bif1 exception route",
            );
            assert!(
                function_body(&module, "tl_guard", 2)
                    .iter()
                    .any(|instruction| matches!(
                        instruction,
                        Instruction::Bif1 { bif, fail, .. }
                            if *bif == tl && *fail != dreamvm_ir::Label::NO_FAIL
                    )),
                "tl_guard/2 must retain its Bif1 fail-label route",
            );
            assert!(
                function_body(&module, "tuple_size_result", 1)
                    .iter()
                    .any(|instruction| matches!(
                        instruction,
                        Instruction::Bif1 { bif, fail, .. }
                            if *bif == tuple_size && *fail == dreamvm_ir::Label::NO_FAIL
                    )),
                "tuple_size_result/1 must retain its fixed non-GC Bif1 exception route",
            );
            assert!(
                function_body(&module, "tuple_size_guard", 2)
                    .iter()
                    .any(|instruction| matches!(
                        instruction,
                        Instruction::Bif1 { bif, fail, .. }
                            if *bif == tuple_size && *fail != dreamvm_ir::Label::NO_FAIL
                    )),
                "tuple_size_guard/2 must retain its Bif1 fail-label route",
            );
            assert!(
                function_body(&module, "not_result", 1)
                    .iter()
                    .any(|instruction| matches!(
                        instruction,
                        Instruction::Bif1 { bif, fail, .. }
                            if *bif == not_bif && *fail == dreamvm_ir::Label::NO_FAIL
                    )),
                "not_result/1 must retain its fixed non-GC Bif1 exception route",
            );
            assert!(
                function_body(&module, "not_guard", 2)
                    .iter()
                    .any(|instruction| matches!(
                        instruction,
                        Instruction::Bif1 { bif, fail, .. }
                            if *bif == not_bif && *fail != dreamvm_ir::Label::NO_FAIL
                    )),
                "not_guard/2 must retain its Bif1 fail-label route",
            );
            assert!(
                function_body(&module, "and_result", 2)
                    .iter()
                    .any(|instruction| matches!(
                        instruction,
                        Instruction::Bif2 { bif, fail, .. }
                            if *bif == and_bif && *fail == dreamvm_ir::Label::NO_FAIL
                    )),
                "and_result/2 must retain its fixed non-GC Bif2 exception route",
            );
            assert!(
                function_body(&module, "and_guard", 3)
                    .iter()
                    .any(|instruction| matches!(
                        instruction,
                        Instruction::Bif2 { bif, fail, .. }
                            if *bif == and_bif && *fail != dreamvm_ir::Label::NO_FAIL
                    )),
                "and_guard/3 must retain its Bif2 fail-label route",
            );
            assert!(
                function_body(&module, "or_result", 2)
                    .iter()
                    .any(|instruction| matches!(
                        instruction,
                        Instruction::Bif2 { bif, fail, .. }
                            if *bif == or_bif && *fail == dreamvm_ir::Label::NO_FAIL
                    )),
                "or_result/2 must retain inet6_udp's fixed non-GC Bif2 value route",
            );
            assert!(
                function_body(&module, "or_guard", 3)
                    .iter()
                    .any(|instruction| matches!(
                        instruction,
                        Instruction::Bif2 { bif, fail, .. }
                            if *bif == or_bif && *fail != dreamvm_ir::Label::NO_FAIL
                    )),
                "or_guard/3 must retain its Bif2 fail-label route",
            );
            assert!(
                function_body(&module, "is_list_result", 1)
                    .iter()
                    .any(|instruction| matches!(
                        instruction,
                        Instruction::Bif1 { bif, fail, .. }
                            if *bif == is_list && *fail == dreamvm_ir::Label::NO_FAIL
                    )),
                "is_list_result/1 must retain erl_anno:is_string/1's fixed non-GC Bif1 value route",
            );
            assert!(
                function_body(&module, "is_list_guard", 1)
                    .iter()
                    .any(|instruction| matches!(
                        instruction,
                        Instruction::IsList { fail, .. }
                            if *fail != dreamvm_ir::Label::NO_FAIL
                    )),
                "is_list_guard/1 must retain erl_anno's separate IsList fail-label route",
            );
            assert!(
                function_body(&module, "is_integer_result", 1)
                    .iter()
                    .any(|instruction| matches!(
                        instruction,
                        Instruction::Bif1 { bif, fail, .. }
                            if *bif == is_integer && *fail == dreamvm_ir::Label::NO_FAIL
                    )),
                "is_integer_result/1 must retain its fixed non-GC Bif1 value route",
            );
            assert!(
                function_body(&module, "is_integer_guard", 1)
                    .iter()
                    .any(|instruction| matches!(
                        instruction,
                        Instruction::IsInteger { fail, .. }
                            if *fail != dreamvm_ir::Label::NO_FAIL
                    )),
                "is_integer_guard/1 must retain its separate IsInteger fail-label route",
            );
            assert!(
                function_body(&module, "is_number_result", 1)
                    .iter()
                    .any(|instruction| matches!(
                        instruction,
                        Instruction::Bif1 { bif, fail, .. }
                            if *bif == is_number && *fail == dreamvm_ir::Label::NO_FAIL
                    )),
                "is_number_result/1 must retain erl_eval's fixed non-GC Bif1 value route",
            );
            assert!(
                function_body(&module, "is_number_guard", 1)
                    .iter()
                    .any(|instruction| matches!(
                        instruction,
                        Instruction::IsNumber { fail, .. }
                            if *fail != dreamvm_ir::Label::NO_FAIL
                    )),
                "is_number_guard/1 must retain erl_eval's separate IsNumber fail-label route",
            );
            assert!(
                function_body(&module, "is_tuple_result", 1)
                    .iter()
                    .any(|instruction| matches!(
                        instruction,
                        Instruction::Bif1 { bif, fail, .. }
                            if *bif == is_tuple && *fail == dreamvm_ir::Label::NO_FAIL
                    )),
                "is_tuple_result/1 must retain qlc_pt's fixed non-GC Bif1 value route",
            );
            assert!(
                function_body(&module, "is_tuple_guard", 1)
                    .iter()
                    .any(|instruction| matches!(
                        instruction,
                        Instruction::IsTuple { fail, .. }
                            if *fail != dreamvm_ir::Label::NO_FAIL
                    )),
                "is_tuple_guard/1 must retain qlc_pt's separate IsTuple fail-label route",
            );
            assert!(
                function_body(&module, "list_to_atom_result", 1).iter().any(
                    |instruction| matches!(
                        instruction,
                        Instruction::CallExt { arity: 1, dest }
                            if dest.process_bif_index() == Some(list_to_atom_process)
                                && module
                                    .atom(dest.module)
                                    .is_some_and(|atom| atom.as_str() == "erlang")
                                && module
                                    .atom(dest.function)
                                    .is_some_and(|atom| atom.as_str() == "list_to_atom")
                    )
                ),
                "list_to_atom_result/1 must retain erl_scan's CallExt1 route",
            );
            assert!(
                function_body(&module, "list_to_atom_gc_bif", 1).iter().any(
                    |instruction| matches!(
                        instruction,
                        Instruction::GcBif1 { bif, fail, .. }
                            if *bif == list_to_atom && *fail != dreamvm_ir::Label::NO_FAIL
                    )
                ),
                "list_to_atom_gc_bif/1 must retain erl_scan's GcBif1 fail-label route",
            );
            assert!(
                function_body(&module, "bit_size_result", 1)
                    .iter()
                    .any(|instruction| matches!(
                        instruction,
                        Instruction::GcBif1 { bif, fail, .. }
                            if *bif == bit_size && *fail == dreamvm_ir::Label::NO_FAIL
                    )),
                "bit_size_result/1 must retain binary:encode_hex1/2's GcBif1 value route",
            );
            assert!(
                function_body(&module, "bit_size_guard", 1)
                    .iter()
                    .any(|instruction| matches!(
                        instruction,
                        Instruction::GcBif1 { bif, fail, .. }
                            if *bif == bit_size && *fail != dreamvm_ir::Label::NO_FAIL
                    )),
                "bit_size_guard/1 must retain its GcBif1 fail-label route",
            );
            for function in ["bit_size_sub_binary", "bit_size_tail_3", "bit_size_tail_9"] {
                assert!(
                    function_body(&module, function, 1)
                        .iter()
                        .any(|instruction| matches!(
                            instruction,
                            Instruction::GcBif1 { bif, fail, .. }
                                if *bif == bit_size && *fail == dreamvm_ir::Label::NO_FAIL
                        )),
                    "{function}/1 must call bit_size/1 directly on its advanced match context",
                );
            }
            assert!(
                function_body(&module, "erlang_binary_part_2_result", 2)
                    .iter()
                    .any(|instruction| matches!(
                        instruction,
                        Instruction::GcBif2 { bif, fail, .. }
                            if *bif == erlang_binary_part_2
                                && *fail == dreamvm_ir::Label::NO_FAIL
                    )),
                "erlang:binary_part/2 must retain its fixed GcBif2 exception route",
            );
            assert!(
                function_body(&module, "erlang_binary_part_3_result", 3)
                    .iter()
                    .any(|instruction| matches!(
                        instruction,
                        Instruction::GcBif3 { bif, fail, .. }
                            if *bif == erlang_binary_part_3
                                && *fail == dreamvm_ir::Label::NO_FAIL
                    )),
                "erlang:binary_part/3 must retain its fixed GcBif3 exception route",
            );
            assert!(
                function_body(&module, "erlang_binary_part_2_guard", 3)
                    .iter()
                    .any(|instruction| matches!(
                        instruction,
                        Instruction::GcBif2 { bif, fail, .. }
                            if *bif == erlang_binary_part_2
                                && *fail != dreamvm_ir::Label::NO_FAIL
                    )),
                "erlang:binary_part/2 guards must retain their GcBif2 fail-label route",
            );
            assert!(
                function_body(&module, "erlang_binary_part_3_guard", 4)
                    .iter()
                    .any(|instruction| matches!(
                        instruction,
                        Instruction::GcBif3 { bif, fail, .. }
                            if *bif == erlang_binary_part_3
                                && *fail != dreamvm_ir::Label::NO_FAIL
                    )),
                "erlang:binary_part/3 guards must retain their GcBif3 fail-label route",
            );
            for (function, arity, expected_bif) in [
                ("binary_part_2_result", 2, binary_part_2),
                ("binary_part_3_result", 3, binary_part_3),
            ] {
                assert!(
                    function_body(&module, function, arity)
                        .iter()
                        .any(|instruction| matches!(
                            instruction,
                            Instruction::CallExt { arity: call_arity, dest }
                                if *call_arity == arity
                                    && dest.arity == arity
                                    && dest.bif_ref() == Some(expected_bif)
                                    && module.atom(dest.module).is_some_and(|atom| atom.as_str() == "binary")
                                    && module.atom(dest.function).is_some_and(|atom| atom.as_str() == "part")
                        )),
                    "{function}/{arity} must retain binary:part/{arity}'s real CallExt route",
                );
            }
            assert!(
                function_body(&module, "is_binary_result", 1)
                    .iter()
                    .any(|instruction| matches!(
                        instruction,
                        Instruction::Bif1 { bif, fail, .. }
                            if *bif == is_binary && *fail == dreamvm_ir::Label::NO_FAIL
                    )),
                "is_binary_result/1 must retain argparse's fixed non-GC Bif1 value route",
            );
            assert!(
                function_body(&module, "is_binary_guard", 1)
                    .iter()
                    .any(|instruction| matches!(
                        instruction,
                        Instruction::IsBinary { fail, .. }
                            if *fail != dreamvm_ir::Label::NO_FAIL
                    )),
                "is_binary_guard/1 must retain code:load_binary/3's IsBinary fail-label route",
            );
            assert!(
                function_body(&module, "is_function_arity_result", 2)
                    .iter()
                    .any(|instruction| matches!(
                        instruction,
                        Instruction::Bif2 { bif, fail, .. }
                            if *bif == is_function_arity
                                && *fail == dreamvm_ir::Label::NO_FAIL
                    )),
                "is_function_arity_result/2 must retain argparse's fixed non-GC Bif2 value route",
            );
            assert!(
                function_body(&module, "is_function_arity_guard", 2)
                    .iter()
                    .any(|instruction| matches!(
                        instruction,
                        Instruction::Bif2 { bif, fail, .. }
                            if *bif == is_function_arity
                                && *fail != dreamvm_ir::Label::NO_FAIL
                    )),
                "dynamic is_function/2 guards must retain their Bif2 fail-label route",
            );
            assert!(
                function_body(&module, "is_function_arity_fixed_guard", 1)
                    .iter()
                    .any(|instruction| matches!(
                        instruction,
                        Instruction::IsFunction2 { fail, .. }
                            if *fail != dreamvm_ir::Label::NO_FAIL
                    )),
                "fixed-arity is_function/2 guards must retain their IsFunction2 fail-label route",
            );
            assert!(
                function_body(&module, "is_integer_range_result", 3)
                    .iter()
                    .any(|instruction| matches!(
                        instruction,
                        Instruction::Bif3 { bif, fail, .. }
                            if *bif == is_integer_range
                                && *fail == dreamvm_ir::Label::NO_FAIL
                    )),
                "is_integer_range_result/3 must retain inet_db's fixed non-GC Bif3 value route",
            );
            assert!(
                function_body(&module, "is_integer_range_guard", 3)
                    .iter()
                    .any(|instruction| matches!(
                        instruction,
                        Instruction::Bif3 { bif, fail, .. }
                            if *bif == is_integer_range
                                && *fail != dreamvm_ir::Label::NO_FAIL
                    )),
                "is_integer_range_guard/3 must retain its Bif3 fail-label route",
            );
            assert!(
                function_body(&module, "is_atom_result", 1)
                    .iter()
                    .any(|instruction| matches!(
                        instruction,
                        Instruction::Bif1 { bif, fail, .. }
                            if *bif == is_atom && *fail == dreamvm_ir::Label::NO_FAIL
                    )),
                "is_atom_result/1 must retain its fixed non-GC Bif1 value route",
            );
            assert!(
                function_body(&module, "is_atom_guard", 1)
                    .iter()
                    .any(|instruction| matches!(
                        instruction,
                        Instruction::IsAtom { fail, .. }
                            if *fail != dreamvm_ir::Label::NO_FAIL
                    )),
                "is_atom_guard/1 must retain its separate IsAtom fail-label route",
            );
            assert!(
                function_body(&module, "is_boolean_result", 1)
                    .iter()
                    .any(|instruction| matches!(
                        instruction,
                        Instruction::Bif1 { bif, fail, .. }
                            if *bif == is_boolean && *fail == dreamvm_ir::Label::NO_FAIL
                    )),
                "is_boolean_result/1 must retain inet_db's fixed non-GC Bif1 value route",
            );
            assert!(
                function_body(&module, "is_boolean_guard", 1)
                    .iter()
                    .any(|instruction| matches!(
                        instruction,
                        Instruction::IsBoolean { fail, .. }
                            if *fail != dreamvm_ir::Label::NO_FAIL
                    )),
                "is_boolean_guard/1 must retain inet_db's separate IsBoolean fail-label route",
            );
            assert!(
                function_body(&module, "abs_result", 1)
                    .iter()
                    .any(|instruction| matches!(
                        instruction,
                        Instruction::GcBif1 { bif, fail, .. }
                            if *bif == abs && *fail == dreamvm_ir::Label::NO_FAIL
                    )),
                "abs_result/1 must retain its fixed GcBif1 exception route",
            );
            assert!(
                function_body(&module, "abs_guard", 2)
                    .iter()
                    .any(|instruction| matches!(
                        instruction,
                        Instruction::GcBif1 { bif, fail, .. }
                            if *bif == abs && *fail != dreamvm_ir::Label::NO_FAIL
                    )),
                "abs_guard/2 must retain its GcBif1 fail-label route",
            );
            assert!(
                function_body(&module, "float_result", 1)
                    .iter()
                    .any(|instruction| matches!(
                        instruction,
                        Instruction::GcBif1 { bif, fail, .. }
                            if *bif == float && *fail == dreamvm_ir::Label::NO_FAIL
                    )),
                "float_result/1 must retain eval_bits's fixed GcBif1 value route",
            );
            assert!(
                function_body(&module, "float_guard", 2)
                    .iter()
                    .any(|instruction| matches!(
                        instruction,
                        Instruction::GcBif1 { bif, fail, .. }
                            if *bif == float && *fail != dreamvm_ir::Label::NO_FAIL
                    )),
                "float_guard/2 must retain qlc_pt's GcBif1 fail-label route",
            );
            assert!(
                function_body(&module, "floor_result", 1)
                    .iter()
                    .any(|instruction| matches!(
                        instruction,
                        Instruction::GcBif1 { bif, fail, .. }
                            if *bif == floor && *fail == dreamvm_ir::Label::NO_FAIL
                    )),
                "floor_result/1 must retain inet_dns's fixed GcBif1 value route",
            );
            assert!(
                function_body(&module, "floor_guard", 2)
                    .iter()
                    .any(|instruction| matches!(
                        instruction,
                        Instruction::GcBif1 { bif, fail, .. }
                            if *bif == floor && *fail != dreamvm_ir::Label::NO_FAIL
                    )),
                "floor_guard/2 must retain its GcBif1 fail-label route",
            );
            assert!(
                function_body(&module, "trunc_result", 1)
                    .iter()
                    .any(|instruction| matches!(
                        instruction,
                        Instruction::GcBif1 { bif, fail, .. }
                            if *bif == trunc && *fail == dreamvm_ir::Label::NO_FAIL
                    )),
                "trunc_result/1 must retain beam_lib's fixed GcBif1 value route",
            );
            assert!(
                function_body(&module, "trunc_guard", 2)
                    .iter()
                    .any(|instruction| matches!(
                        instruction,
                        Instruction::GcBif1 { bif, fail, .. }
                            if *bif == trunc && *fail != dreamvm_ir::Label::NO_FAIL
                    )),
                "trunc_guard/2 must retain its GcBif1 fail-label route",
            );
            assert!(
                function_body(&module, "round_result", 1)
                    .iter()
                    .any(|instruction| matches!(
                        instruction,
                        Instruction::GcBif1 { bif, fail, .. }
                            if *bif == round && *fail == dreamvm_ir::Label::NO_FAIL
                    )),
                "round_result/1 must retain its fixed GcBif1 exception route",
            );
            assert!(
                function_body(&module, "round_guard", 2)
                    .iter()
                    .any(|instruction| matches!(
                        instruction,
                        Instruction::GcBif1 { bif, fail, .. }
                            if *bif == round && *fail != dreamvm_ir::Label::NO_FAIL
                    )),
                "round_guard/2 must retain its GcBif1 fail-label route",
            );
            assert!(
                function_body(&module, "neg_result", 1)
                    .iter()
                    .any(|instruction| matches!(
                        instruction,
                        Instruction::GcBif1 { bif, fail, .. }
                            if *bif == neg && *fail == dreamvm_ir::Label::NO_FAIL
                    )),
                "neg_result/1 must retain its fixed GcBif1 exception route",
            );
            assert!(
                function_body(&module, "neg_guard", 2)
                    .iter()
                    .any(|instruction| matches!(
                        instruction,
                        Instruction::GcBif1 { bif, fail, .. }
                            if *bif == neg && *fail != dreamvm_ir::Label::NO_FAIL
                    )),
                "neg_guard/2 must retain its GcBif1 fail-label route",
            );
            assert!(
                function_body(&module, "bnot_result", 1)
                    .iter()
                    .any(|instruction| matches!(
                        instruction,
                        Instruction::GcBif1 { bif, fail, .. }
                            if *bif == bnot && *fail == dreamvm_ir::Label::NO_FAIL
                    )),
                "bnot_result/1 must retain its fixed GcBif1 exception route",
            );
            assert!(
                function_body(&module, "bnot_guard", 2)
                    .iter()
                    .any(|instruction| matches!(
                        instruction,
                        Instruction::GcBif1 { bif, fail, .. }
                            if *bif == bnot && *fail != dreamvm_ir::Label::NO_FAIL
                    )),
                "bnot_guard/2 must retain its GcBif1 fail-label route",
            );
            assert!(
                function_body(&module, "band_result", 2)
                    .iter()
                    .any(|instruction| matches!(
                        instruction,
                        Instruction::GcBif2 { bif, fail, .. }
                            if *bif == band && *fail == dreamvm_ir::Label::NO_FAIL
                    )),
                "band_result/2 must retain its fixed GcBif2 exception route",
            );
            assert!(
                function_body(&module, "band_guard", 3)
                    .iter()
                    .any(|instruction| matches!(
                        instruction,
                        Instruction::GcBif2 { bif, fail, .. }
                            if *bif == band && *fail != dreamvm_ir::Label::NO_FAIL
                    )),
                "band_guard/3 must retain its GcBif2 fail-label route",
            );
            assert!(
                function_body(&module, "bor_result", 2)
                    .iter()
                    .any(|instruction| matches!(
                        instruction,
                        Instruction::GcBif2 { bif, fail, .. }
                            if *bif == bor && *fail == dreamvm_ir::Label::NO_FAIL
                    )),
                "bor_result/2 must retain its fixed GcBif2 exception route",
            );
            assert!(
                function_body(&module, "bor_guard", 3)
                    .iter()
                    .any(|instruction| matches!(
                        instruction,
                        Instruction::GcBif2 { bif, fail, .. }
                            if *bif == bor && *fail != dreamvm_ir::Label::NO_FAIL
                    )),
                "bor_guard/3 must retain its GcBif2 fail-label route",
            );
            assert!(
                function_body(&module, "bsl_result", 2)
                    .iter()
                    .any(|instruction| matches!(
                        instruction,
                        Instruction::GcBif2 { bif, fail, .. }
                            if *bif == bsl && *fail == dreamvm_ir::Label::NO_FAIL
                    )),
                "bsl_result/2 must retain its fixed GcBif2 exception route",
            );
            assert!(
                function_body(&module, "bsl_guard", 3)
                    .iter()
                    .any(|instruction| matches!(
                        instruction,
                        Instruction::GcBif2 { bif, fail, .. }
                            if *bif == bsl && *fail != dreamvm_ir::Label::NO_FAIL
                    )),
                "bsl_guard/3 must retain its GcBif2 fail-label route",
            );
            assert!(
                function_body(&module, "bsr_result", 2)
                    .iter()
                    .any(|instruction| matches!(
                        instruction,
                        Instruction::GcBif2 { bif, fail, .. }
                            if *bif == bsr && *fail == dreamvm_ir::Label::NO_FAIL
                    )),
                "bsr_result/2 must retain its fixed GcBif2 exception route",
            );
            assert!(
                function_body(&module, "bsr_guard", 3)
                    .iter()
                    .any(|instruction| matches!(
                        instruction,
                        Instruction::GcBif2 { bif, fail, .. }
                            if *bif == bsr && *fail != dreamvm_ir::Label::NO_FAIL
                    )),
                "bsr_guard/3 must retain its GcBif2 fail-label route",
            );
            assert!(
                function_body(&module, "bxor_result", 2)
                    .iter()
                    .any(|instruction| matches!(
                        instruction,
                        Instruction::GcBif2 { bif, fail, .. }
                            if *bif == bxor && *fail == dreamvm_ir::Label::NO_FAIL
                    )),
                "bxor_result/2 must retain its fixed GcBif2 exception route",
            );
            assert!(
                function_body(&module, "bxor_guard", 3)
                    .iter()
                    .any(|instruction| matches!(
                        instruction,
                        Instruction::GcBif2 { bif, fail, .. }
                            if *bif == bxor && *fail != dreamvm_ir::Label::NO_FAIL
                    )),
                "bxor_guard/3 must retain its GcBif2 fail-label route",
            );
            assert!(
                function_body(&module, "div_result", 2)
                    .iter()
                    .any(|instruction| matches!(
                        instruction,
                        Instruction::GcBif2 { bif, fail, .. }
                            if *bif == div && *fail == dreamvm_ir::Label::NO_FAIL
                    )),
                "div_result/2 must retain its fixed GcBif2 exception route",
            );
            assert!(
                function_body(&module, "div_guard", 3)
                    .iter()
                    .any(|instruction| matches!(
                        instruction,
                        Instruction::GcBif2 { bif, fail, .. }
                            if *bif == div && *fail != dreamvm_ir::Label::NO_FAIL
                    )),
                "div_guard/3 must retain its GcBif2 fail-label route",
            );
            assert!(
                function_body(&module, "rem_result", 2)
                    .iter()
                    .any(|instruction| matches!(
                        instruction,
                        Instruction::GcBif2 { bif, fail, .. }
                            if *bif == rem && *fail == dreamvm_ir::Label::NO_FAIL
                    )),
                "rem_result/2 must retain its fixed GcBif2 exception route",
            );
            assert!(
                function_body(&module, "rem_guard", 3)
                    .iter()
                    .any(|instruction| matches!(
                        instruction,
                        Instruction::GcBif2 { bif, fail, .. }
                            if *bif == rem && *fail != dreamvm_ir::Label::NO_FAIL
                    )),
                "rem_guard/3 must retain its GcBif2 fail-label route",
            );
            assert!(
                function_body(&module, "is_map_key_result", 2)
                    .iter()
                    .any(|instruction| matches!(
                        instruction,
                        Instruction::Bif2 { bif, fail, .. }
                            if *bif == is_map_key && *fail == dreamvm_ir::Label::NO_FAIL
                    )),
                "is_map_key_result/2 must retain its fixed non-GC Bif2 exception route",
            );
            assert!(
                function_body(&module, "is_map_key_guard", 2)
                    .iter()
                    .any(|instruction| matches!(
                        instruction,
                        Instruction::Bif2 { bif, fail, .. }
                            if *bif == is_map_key && *fail != dreamvm_ir::Label::NO_FAIL
                    )),
                "is_map_key_guard/2 must retain its Bif2 fail-label route",
            );
            assert!(
                function_body(&module, "map_get_result", 2)
                    .iter()
                    .any(|instruction| matches!(
                        instruction,
                        Instruction::Bif2 { bif, fail, .. }
                            if *bif == map_get && *fail == dreamvm_ir::Label::NO_FAIL
                    )),
                "map_get_result/2 must retain its fixed non-GC Bif2 exception route",
            );
            assert!(
                function_body(&module, "map_get_guard", 3)
                    .iter()
                    .any(|instruction| matches!(
                        instruction,
                        Instruction::Bif2 { bif, fail, .. }
                            if *bif == map_get && *fail != dreamvm_ir::Label::NO_FAIL
                    )),
                "map_get_guard/3 must retain its Bif2 fail-label route",
            );
        }
        let mut scheduler = Scheduler::new(AtomTable::default(), bif_table);
        let owner = scheduler
            .activate_portable_module(Arc::new(module))
            .expect("activate exact selected map owner");
        Self { scheduler, owner }
    }

    fn spawn(&mut self, function: &str, args: Vec<EtfTerm>) -> dreamvm_term::Pid {
        let function = self
            .scheduler
            .atom_table()
            .intern(function)
            .expect("intern map fixture function");
        let entry = self
            .scheduler
            .prepare_selected_direct_entry(function, &args)
            .expect("prepare selected get_map_elements arguments");
        self.scheduler
            .spawn_activated_module(Arc::clone(&self.owner), entry, SpawnOpts::default())
    }

    fn drive_to_exit_owned(&mut self, entry: &dreamvm_term::Pid) -> OwnedTerm {
        for _ in 0..DRIVE_BUDGET {
            match self.scheduler.run_one() {
                RunResult::Exited(pid, SchedulerExitReason::Normal, value) if pid == *entry => {
                    assert!(
                        !self.scheduler.test_contains_resident(entry),
                        "the selected terminal must retire its process and resident roots",
                    );
                    return value;
                }
                RunResult::Exited(pid, reason, _) if pid == *entry => {
                    panic!("selected get_map_elements fixture exited abnormally: {reason:?}")
                }
                RunResult::Exception(pid, error) if pid == *entry => {
                    panic!("selected get_map_elements fixture raised: {error:?}")
                }
                RunResult::NodeTerminated(_) | RunResult::HaltRequested(_) => {
                    panic!("node terminated while driving selected get_map_elements fixture")
                }
                _ => {}
            }
        }
        panic!("selected get_map_elements fixture exceeded its scheduler budget")
    }

    fn drive_to_exit(&mut self, entry: &dreamvm_term::Pid) -> Vec<Token> {
        decode(self.drive_to_exit_owned(entry))
    }

    fn run(&mut self, function: &str, args: Vec<EtfTerm>) -> Vec<Token> {
        let entry = self.spawn(function, args);
        self.drive_to_exit(&entry)
    }

    fn run_etf(&mut self, function: &str, args: Vec<EtfTerm>) -> EtfTerm {
        let entry = self.spawn(function, args);
        dreamvm_etf::owned_to_etf(self.drive_to_exit_owned(&entry))
            .expect("selected arithmetic result is ETF-portable")
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
#[test]
fn selected_get_map_elements_matches_pinned_otp() {
    let mut scenario = Scenario::new(FIXTURE);
    assert_eq!(
        scenario.run("get_pair", vec![flat_map(), integer(1), integer(2)]),
        vec![
            Token::BeginTuple(2),
            Token::Small(10),
            Token::Small(20),
            Token::End,
        ],
    );
    let mut sequential_scenario = Scenario::new(SEQUENTIAL_FIXTURE);
    let sequential = EtfTerm::Map(vec![(atom("a"), integer(10)), (atom("b"), integer(20))]);
    assert_eq!(
        sequential_scenario.run("success", vec![sequential.clone()]),
        vec![
            Token::BeginTuple(2),
            Token::Small(10),
            Token::Small(20),
            Token::End,
        ],
    );
    assert_eq!(
        sequential_scenario.run("partial_miss", vec![sequential.clone(), atom("sentinel")],),
        vec![Token::Small(10)],
    );
    assert_eq!(
        sequential_scenario.run("xy_alias", vec![sequential]),
        vec![
            Token::BeginTuple(2),
            Token::Small(10),
            Token::Small(20),
            Token::End,
        ],
    );
    assert_eq!(
        scenario.run("get_pair", vec![hamt_map(), integer(0), integer(39)]),
        vec![
            Token::BeginTuple(2),
            Token::Small(0),
            Token::Small(390),
            Token::End,
        ],
    );
    assert_eq!(
        scenario.run("get_dynamic_literal", vec![mixed_map(), integer(1)],),
        vec![
            Token::BeginTuple(2),
            Token::Small(10),
            Token::BeginTuple(2),
            Token::Atom("literal".to_owned()),
            Token::Atom("value".to_owned()),
            Token::End,
            Token::End,
        ],
    );
    assert_eq!(
        scenario.run("get_from_literal", vec![integer(1)]),
        vec![
            Token::BeginTuple(2),
            Token::Atom("literal".to_owned()),
            Token::Atom("value".to_owned()),
            Token::End,
        ],
    );
    assert_eq!(
        scenario.run(
            "get_pair_guarded",
            vec![hamt_map(), integer(0), integer(99), atom("sentinel")],
        ),
        vec![
            Token::BeginTuple(2),
            Token::Atom("absent".to_owned()),
            Token::Atom("sentinel".to_owned()),
            Token::End,
        ],
    );

    let Some(output) = run_pinned_otp() else {
        eprintln!("pinned OTP unavailable; get_map_elements oracle excluded precisely");
        return;
    };
    assert_eq!(
        output,
        "{10,20}\n{0,390}\n{10,{literal,value}}\n{literal,value}\n{absent,sentinel}\n{10,20}\n10\n{10,20}\n",
    );
}

#[cfg(feature = "term-heap-kernel-migration")]
#[test]
fn selected_map_size_matches_pinned_otp_for_admitted_maps_and_badmap() {
    let success = |size| {
        vec![
            Token::BeginTuple(2),
            Token::Atom("ok".to_owned()),
            Token::Small(size),
            Token::End,
        ]
    };
    let mut scenario = Scenario::new(FIXTURE);
    assert_eq!(
        scenario.run("map_size_result", vec![EtfTerm::Map(Vec::new())]),
        success(0),
    );
    assert_eq!(
        scenario.run("map_size_result", vec![flat_map()]),
        success(2),
    );
    assert_eq!(
        scenario.run("map_size_result", vec![hamt_map()]),
        success(40),
    );
    assert_eq!(
        scenario.run("map_size_result", vec![compound_non_map()]),
        expected_map_size_badmap(),
    );
    assert_eq!(
        scenario.run("map_size_guard", vec![compound_non_map()]),
        vec![Token::Atom("not_map".to_owned())],
        "a non-map guard follows its fail label without materializing badmap",
    );

    let Some(output) = run_map_size_pinned_otp() else {
        eprintln!("pinned OTP unavailable; map_size oracle excluded precisely");
        return;
    };
    assert_eq!(
        output,
        "{ok,0}\n{ok,2}\n{ok,40}\n{error,{badmap,{not_a_map,{nested,42}}},{erlang,map_size,{not_a_map,{nested,42}},erl_erts_errors}}\nnot_map\n",
    );
}

#[cfg(feature = "term-heap-kernel-migration")]
#[test]
fn selected_element_matches_pinned_otp_for_positions_badarg_and_guard() {
    let mut scenario = Scenario::new(FIXTURE);
    assert_eq!(
        scenario.run(
            "element_result",
            vec![integer(1), EtfTerm::Tuple(vec![atom("first")])],
        ),
        expected_ok(vec![Token::Atom("first".to_owned())]),
    );
    assert_eq!(
        scenario.run(
            "element_result",
            vec![
                integer(2),
                EtfTerm::Tuple(vec![
                    atom("left"),
                    EtfTerm::Tuple(vec![atom("nested"), integer(42)]),
                    atom("right"),
                ]),
            ],
        ),
        expected_ok(vec![
            Token::BeginTuple(2),
            Token::Atom("nested".to_owned()),
            Token::Small(42),
            Token::End,
        ]),
    );
    assert_eq!(
        scenario.run(
            "element_result",
            vec![
                integer(4),
                EtfTerm::Tuple(vec![atom("a"), atom("b"), atom("c"), atom("last")]),
            ],
        ),
        expected_ok(vec![Token::Atom("last".to_owned())]),
    );

    let tuple_ab = || {
        vec![
            Token::BeginTuple(2),
            Token::Atom("a".to_owned()),
            Token::Atom("b".to_owned()),
            Token::End,
        ]
    };
    for (index, tuple, expected) in [
        (
            atom("bad_index"),
            atom("not_a_tuple"),
            expected_element_badarg(
                vec![Token::Atom("bad_index".to_owned())],
                vec![Token::Atom("not_a_tuple".to_owned())],
            ),
        ),
        (
            integer(1),
            atom("not_a_tuple"),
            expected_element_badarg(
                vec![Token::Small(1)],
                vec![Token::Atom("not_a_tuple".to_owned())],
            ),
        ),
        (
            integer(0),
            EtfTerm::Tuple(vec![atom("a"), atom("b")]),
            expected_element_badarg(vec![Token::Small(0)], tuple_ab()),
        ),
        (
            integer(-1),
            EtfTerm::Tuple(vec![atom("a"), atom("b")]),
            expected_element_badarg(vec![Token::Small(-1)], tuple_ab()),
        ),
        (
            integer(3),
            EtfTerm::Tuple(vec![atom("a"), atom("b")]),
            expected_element_badarg(vec![Token::Small(3)], tuple_ab()),
        ),
        (
            positive_big_index(),
            EtfTerm::Tuple(vec![atom("a"), atom("b")]),
            expected_element_badarg(
                vec![Token::BigInt {
                    negative: false,
                    limbs: vec![0, 65_536],
                }],
                tuple_ab(),
            ),
        ),
    ] {
        assert_eq!(scenario.run("element_result", vec![index, tuple]), expected,);
    }
    assert_eq!(
        scenario.run(
            "element_guard",
            vec![
                integer(2),
                EtfTerm::Tuple(vec![atom("not_selected"), atom("selected")]),
            ],
        ),
        vec![Token::Atom("selected".to_owned())],
        "a valid element guard returns through its success clause",
    );
    assert_eq!(
        scenario.run(
            "element_guard",
            vec![atom("bad_index"), atom("not_a_tuple")],
        ),
        vec![Token::Atom("not_element".to_owned())],
        "a dual-invalid guard follows its fail label without materializing badarg",
    );

    let Some(output) = run_element_pinned_otp() else {
        eprintln!("pinned OTP unavailable; element oracle excluded precisely");
        return;
    };
    assert_eq!(
        output,
        "{ok,first}\n{ok,{nested,42}}\n{ok,last}\n{error,badarg,{erlang,element,bad_index,not_a_tuple,erl_erts_errors}}\n{error,badarg,{erlang,element,1,not_a_tuple,erl_erts_errors}}\n{error,badarg,{erlang,element,0,{a,b},erl_erts_errors}}\n{error,badarg,{erlang,element,-1,{a,b},erl_erts_errors}}\n{error,badarg,{erlang,element,3,{a,b},erl_erts_errors}}\n{error,badarg,{erlang,element,1208925819614629174706176,{a,b},erl_erts_errors}}\nselected\nnot_element\n",
    );
}

#[cfg(feature = "term-heap-kernel-migration")]
#[test]
fn selected_byte_size_matches_pinned_otp_for_binary_bitstring_badarg_and_guard() {
    let success = |size| {
        vec![
            Token::BeginTuple(2),
            Token::Atom("ok".to_owned()),
            Token::Small(size),
            Token::End,
        ]
    };
    let mut scenario = Scenario::new(FIXTURE);
    assert_eq!(
        scenario.run("byte_size_result", vec![EtfTerm::Binary(Vec::new())]),
        success(0),
    );
    assert_eq!(
        scenario.run("byte_size_result", vec![EtfTerm::Binary(vec![1, 2, 3])],),
        success(3),
    );
    assert_eq!(
        scenario.run(
            "byte_size_sub_binary",
            vec![EtfTerm::Binary(vec![0, 1, 2, 3])],
        ),
        vec![Token::Small(3)],
        "a byte-aligned sub-binary reports its sliced byte count",
    );
    assert_eq!(
        scenario.run("byte_size_tail_3", vec![EtfTerm::Binary(vec![0b1010_0000])],),
        vec![Token::Small(1)],
        "a three-bit tail rounds up to one byte",
    );
    assert_eq!(
        scenario.run(
            "byte_size_tail_9",
            vec![EtfTerm::Binary(vec![0b1100_1000, 0xff])],
        ),
        vec![Token::Small(2)],
        "a nine-bit tail rounds up to two bytes",
    );
    assert_eq!(
        scenario.run("byte_size_result", vec![compound_non_bitstring()]),
        expected_byte_size_badarg(),
    );
    assert_eq!(
        scenario.run("byte_size_guard", vec![EtfTerm::Binary(vec![1, 2])],),
        vec![Token::Atom("two_bytes".to_owned())],
        "a valid byte_size guard returns through its success clause",
    );
    assert_eq!(
        scenario.run("byte_size_guard", vec![compound_non_bitstring()]),
        vec![Token::Atom("not_bitstring".to_owned())],
        "a non-bitstring guard follows its fail label without materializing badarg",
    );

    let Some(output) = run_byte_size_pinned_otp() else {
        eprintln!("pinned OTP unavailable; byte_size oracle excluded precisely");
        return;
    };
    assert_eq!(
        output,
        "{ok,0}\n{ok,3}\n3\n1\n2\n{error,badarg,{erlang,byte_size,{not_a_bitstring,{nested,42}},erl_erts_errors}}\ntwo_bytes\nnot_bitstring\n",
    );
}

#[cfg(feature = "term-heap-kernel-migration")]
#[test]
fn selected_bit_size_matches_pinned_otp_for_bitstrings_contexts_badarg_and_guard() {
    let mut scenario = Scenario::new(FIXTURE);
    let invalid = compound_non_integer();
    let partial3 = is_binary_partial(3);
    let partial9 = is_binary_partial(9);
    let actual = etf_list(vec![
        scenario.run_etf("bit_size_result", vec![EtfTerm::Binary(vec![])]),
        scenario.run_etf("bit_size_result", vec![EtfTerm::Binary(vec![1, 2, 3])]),
        scenario.run_etf("bit_size_sub_binary", vec![EtfTerm::Binary(vec![0])]),
        scenario.run_etf(
            "bit_size_sub_binary",
            vec![EtfTerm::Binary(vec![0, 1, 2, 3])],
        ),
        scenario.run_etf("bit_size_tail_3", vec![EtfTerm::Binary(vec![0b1010_0000])]),
        scenario.run_etf(
            "bit_size_tail_9",
            vec![EtfTerm::Binary(vec![0b1100_1000, 0xff])],
        ),
        scenario.run_etf("bit_size_result", vec![partial3]),
        scenario.run_etf("bit_size_result", vec![partial9.clone()]),
        scenario.run_etf("bit_size_result", vec![invalid.clone()]),
        scenario.run_etf("bit_size_guard", vec![partial9]),
        scenario.run_etf("bit_size_guard", vec![invalid]),
    ]);

    let expected = expected_bit_size_rows();
    assert_eq!(actual, expected);
    let Some(pinned) = run_bit_size_pinned_otp() else {
        eprintln!("pinned OTP unavailable; bit_size oracle excluded precisely");
        return;
    };
    assert_eq!(pinned, expected);
}

#[cfg(feature = "term-heap-kernel-migration")]
#[test]
fn selected_binary_part_four_mfas_match_pinned_otp_for_ranges_errors_and_guards() {
    let mut scenario = Scenario::new(FIXTURE);
    let subject = binary_part_subject();
    let compound = binary_part_compound_nonbinary();
    let p59 = etf_power_of_two(59, false);
    let p80 = etf_power_of_two(80, false);
    let u64_max = etf_power_of_two_minus_one(64);
    let n80 = etf_power_of_two(80, true);
    let i64_min = etf_power_of_two(63, true);
    let actual = etf_list(vec![
        scenario.run_etf(
            "erlang_binary_part_3_result",
            vec![subject.clone(), etf_integer(1), etf_integer(3)],
        ),
        scenario.run_etf(
            "erlang_binary_part_3_result",
            vec![subject.clone(), etf_integer(6), etf_integer(0)],
        ),
        scenario.run_etf(
            "erlang_binary_part_3_result",
            vec![subject.clone(), etf_integer(4), etf_integer(-2)],
        ),
        scenario.run_etf(
            "erlang_binary_part_2_result",
            vec![
                subject.clone(),
                EtfTerm::Tuple(vec![etf_integer(1), etf_integer(3)]),
            ],
        ),
        scenario.run_etf(
            "erlang_binary_part_2_result",
            vec![
                subject.clone(),
                EtfTerm::Tuple(vec![etf_integer(4), etf_integer(-2)]),
            ],
        ),
        scenario.run_etf(
            "binary_part_3_result",
            vec![subject.clone(), etf_integer(1), etf_integer(3)],
        ),
        scenario.run_etf(
            "binary_part_3_result",
            vec![subject.clone(), etf_integer(6), etf_integer(0)],
        ),
        scenario.run_etf(
            "binary_part_2_result",
            vec![
                subject.clone(),
                EtfTerm::Tuple(vec![etf_integer(4), etf_integer(-2)]),
            ],
        ),
        scenario.run_etf(
            "erlang_binary_part_3_result",
            vec![compound.clone(), etf_integer(0), etf_integer(1)],
        ),
        scenario.run_etf(
            "erlang_binary_part_3_result",
            vec![subject.clone(), etf_integer(-1), etf_integer(1)],
        ),
        scenario.run_etf(
            "erlang_binary_part_3_result",
            vec![subject.clone(), p80.clone(), etf_integer(0)],
        ),
        scenario.run_etf(
            "erlang_binary_part_3_result",
            vec![subject.clone(), u64_max.clone(), etf_integer(1)],
        ),
        scenario.run_etf(
            "erlang_binary_part_3_result",
            vec![subject.clone(), etf_integer(0), n80],
        ),
        scenario.run_etf(
            "erlang_binary_part_3_result",
            vec![subject.clone(), etf_integer(0), i64_min.clone()],
        ),
        scenario.run_etf(
            "erlang_binary_part_3_result",
            vec![is_binary_partial(3), etf_integer(0), etf_integer(0)],
        ),
        scenario.run_etf(
            "erlang_binary_part_2_result",
            vec![subject.clone(), etf_atom("not_a_range")],
        ),
        scenario.run_etf(
            "erlang_binary_part_2_result",
            vec![
                subject.clone(),
                EtfTerm::Tuple(vec![etf_integer(1), etf_integer(2), etf_integer(3)]),
            ],
        ),
        scenario.run_etf(
            "erlang_binary_part_2_result",
            vec![
                subject.clone(),
                EtfTerm::Tuple(vec![p59.clone(), etf_integer(0)]),
            ],
        ),
        scenario.run_etf(
            "binary_part_3_result",
            vec![compound, etf_integer(0), etf_integer(1)],
        ),
        scenario.run_etf(
            "binary_part_3_result",
            vec![subject.clone(), p80, etf_integer(0)],
        ),
        scenario.run_etf(
            "binary_part_3_result",
            vec![subject.clone(), u64_max, etf_integer(1)],
        ),
        scenario.run_etf(
            "binary_part_3_result",
            vec![subject.clone(), etf_integer(0), i64_min],
        ),
        scenario.run_etf(
            "binary_part_2_result",
            vec![subject.clone(), etf_atom("not_a_range")],
        ),
        scenario.run_etf(
            "binary_part_2_result",
            vec![
                subject.clone(),
                EtfTerm::Tuple(vec![etf_integer(1), etf_integer(2), etf_integer(3)]),
            ],
        ),
        scenario.run_etf(
            "binary_part_2_result",
            vec![subject.clone(), EtfTerm::Tuple(vec![p59, etf_integer(0)])],
        ),
        scenario.run_etf(
            "erlang_binary_part_3_guard",
            vec![
                subject.clone(),
                etf_integer(1),
                etf_integer(2),
                EtfTerm::Binary(vec![1, 2]),
            ],
        ),
        scenario.run_etf(
            "erlang_binary_part_3_guard",
            vec![
                subject.clone(),
                etf_power_of_two(80, false),
                etf_integer(0),
                EtfTerm::Binary(vec![]),
            ],
        ),
        scenario.run_etf(
            "erlang_binary_part_2_guard",
            vec![
                subject.clone(),
                EtfTerm::Tuple(vec![etf_integer(4), etf_integer(-2)]),
                EtfTerm::Binary(vec![2, 3]),
            ],
        ),
        scenario.run_etf(
            "erlang_binary_part_2_guard",
            vec![subject, etf_atom("not_a_range"), EtfTerm::Binary(vec![])],
        ),
    ]);
    let expected = expected_binary_part_rows();
    assert_eq!(actual, expected);

    let thresholds = scenario.run_etf(
        "binary_part_unaligned_thresholds",
        vec![is_binary_partial(533)],
    );
    assert_eq!(thresholds, expected_binary_part_unaligned_thresholds());

    let mut live_scenario = Scenario::new(BITSTRING_BADARG_FIXTURE);
    let live = live_scenario.run_etf(
        "binary_part_live_match_context",
        vec![is_binary_partial(13)],
    );
    assert_eq!(live, EtfTerm::Binary(vec![u8::MAX]));

    let Some((pinned_rows, pinned_thresholds, pinned_live)) = run_binary_part_pinned_otp() else {
        eprintln!("pinned OTP unavailable; four-MFA binary_part oracle excluded precisely");
        return;
    };
    assert_eq!(pinned_rows, expected);
    assert_eq!(pinned_thresholds, thresholds);
    assert_eq!(pinned_live, live);
}

#[cfg(feature = "term-heap-kernel-migration")]
#[test]
fn selected_hd_matches_pinned_otp_for_proper_improper_badarg_and_guards() {
    let mut scenario = Scenario::new(FIXTURE);
    let improper = hd_improper_list();
    let head = hd_compound_head();
    let nonlist = compound_non_integer();
    let actual = etf_list(vec![
        scenario.run_etf(
            "hd_result",
            vec![etf_list(vec![etf_atom("first"), etf_atom("second")])],
        ),
        scenario.run_etf("hd_result", vec![improper.clone()]),
        scenario.run_etf("hd_result", vec![EtfTerm::Nil]),
        scenario.run_etf("hd_result", vec![nonlist.clone()]),
        scenario.run_etf("hd_guard", vec![improper, head]),
        scenario.run_etf("hd_guard", vec![EtfTerm::Nil, etf_atom("missing")]),
        scenario.run_etf("hd_guard", vec![nonlist, etf_atom("missing")]),
    ]);

    let expected = expected_hd_rows();
    assert_eq!(actual, expected);
    let Some(pinned) = run_hd_pinned_otp() else {
        eprintln!("pinned OTP unavailable; hd oracle excluded precisely");
        return;
    };
    assert_eq!(pinned, expected);
}

#[cfg(feature = "term-heap-kernel-migration")]
#[test]
fn selected_tl_matches_pinned_otp_for_proper_improper_badarg_and_guards() {
    let mut scenario = Scenario::new(FIXTURE);
    let compound_tail = tl_compound_tail();
    let compound_improper = tl_improper(compound_tail.clone());
    let noncons = compound_non_integer();
    let actual = etf_list(vec![
        scenario.run_etf(
            "tl_result",
            vec![etf_list(vec![
                etf_atom("first"),
                etf_atom("second"),
                etf_atom("third"),
            ])],
        ),
        scenario.run_etf("tl_result", vec![etf_list(vec![etf_atom("only")])]),
        scenario.run_etf("tl_result", vec![tl_improper(etf_atom("tail_atom"))]),
        scenario.run_etf("tl_result", vec![compound_improper.clone()]),
        scenario.run_etf("tl_result", vec![tl_improper(etf_power_of_two(100, false))]),
        scenario.run_etf("tl_result", vec![EtfTerm::Nil]),
        scenario.run_etf("tl_result", vec![noncons.clone()]),
        scenario.run_etf("tl_guard", vec![compound_improper, compound_tail]),
        scenario.run_etf("tl_guard", vec![EtfTerm::Nil, etf_atom("missing")]),
        scenario.run_etf("tl_guard", vec![noncons, etf_atom("missing")]),
    ]);

    let expected = expected_tl_rows();
    assert_eq!(actual, expected);
    let Some(pinned) = run_tl_pinned_otp() else {
        eprintln!("pinned OTP unavailable; tl oracle excluded precisely");
        return;
    };
    assert_eq!(pinned, expected);
}

#[cfg(feature = "term-heap-kernel-migration")]
#[test]
fn selected_tuple_size_matches_pinned_otp_for_tuple_badarg_and_guards() {
    let mut scenario = Scenario::new(FIXTURE);
    let nested = tuple_size_nested_tuple();
    let non_tuple = tuple_size_compound_non_tuple();
    let actual = etf_list(vec![
        scenario.run_etf("tuple_size_result", vec![EtfTerm::Tuple(vec![])]),
        scenario.run_etf(
            "tuple_size_result",
            vec![EtfTerm::Tuple(vec![etf_atom("one")])],
        ),
        scenario.run_etf("tuple_size_result", vec![nested.clone()]),
        scenario.run_etf("tuple_size_result", vec![non_tuple.clone()]),
        scenario.run_etf("tuple_size_guard", vec![nested, etf_integer(3)]),
        scenario.run_etf("tuple_size_guard", vec![non_tuple, etf_integer(0)]),
    ]);
    let expected = expected_tuple_size_rows();
    assert_eq!(actual, expected);
    let Some(pinned) = run_tuple_size_pinned_otp() else {
        eprintln!("pinned OTP unavailable; tuple_size oracle excluded precisely");
        return;
    };
    assert_eq!(pinned, expected);
}

#[cfg(feature = "term-heap-kernel-migration")]
#[test]
fn selected_not_matches_pinned_otp_for_booleans_badarg_and_guards() {
    let mut scenario = Scenario::new(FIXTURE);
    let compound = compound_non_integer();
    let mut actual = [
        etf_atom("true"),
        etf_atom("false"),
        etf_atom("ok"),
        etf_atom("undefined"),
        etf_atom("TRUE"),
        compound.clone(),
        etf_integer(42),
    ]
    .into_iter()
    .map(|argument| scenario.run_etf("not_result", vec![argument]))
    .collect::<Vec<_>>();
    actual.push(scenario.run_etf("not_guard", vec![etf_atom("true"), etf_atom("false")]));
    actual.push(scenario.run_etf("not_guard", vec![etf_atom("false"), etf_atom("true")]));
    actual.push(scenario.run_etf("not_guard", vec![etf_atom("ok"), etf_atom("false")]));
    actual.push(scenario.run_etf("not_guard", vec![compound, etf_atom("false")]));

    let expected = expected_not_rows();
    assert_eq!(etf_list(actual), expected);
    let Some(pinned) = run_not_pinned_otp() else {
        eprintln!("pinned OTP unavailable; not oracle excluded precisely");
        return;
    };
    assert_eq!(pinned, expected);
}

#[cfg(feature = "term-heap-kernel-migration")]
#[test]
fn selected_and_matches_pinned_otp_for_strict_booleans_badarg_and_guards() {
    let mut scenario = Scenario::new(FIXTURE);
    let mut actual = and_expression_cases()
        .into_iter()
        .map(|(left, right)| scenario.run_etf("and_result", vec![left, right]))
        .collect::<Vec<_>>();
    actual.extend(
        and_guard_cases()
            .into_iter()
            .map(|(left, right, expected)| {
                scenario.run_etf("and_guard", vec![left, right, expected])
            }),
    );

    let expected = expected_and_rows();
    assert_eq!(etf_list(actual), expected);
    let Some(pinned) = run_and_pinned_otp() else {
        eprintln!("pinned OTP unavailable; and oracle excluded precisely");
        return;
    };
    assert_eq!(pinned, expected);
}

#[cfg(feature = "term-heap-kernel-migration")]
#[test]
fn selected_or_matches_pinned_otp_for_strict_booleans_badarg_and_guards() {
    let mut scenario = Scenario::new(FIXTURE);
    let mut actual = or_expression_cases()
        .into_iter()
        .map(|(left, right)| scenario.run_etf("or_result", vec![left, right]))
        .collect::<Vec<_>>();
    actual.extend(
        or_guard_cases().into_iter().map(|(left, right, expected)| {
            scenario.run_etf("or_guard", vec![left, right, expected])
        }),
    );

    let expected = expected_or_rows();
    assert_eq!(etf_list(actual), expected);
    let Some(pinned) = run_or_pinned_otp() else {
        eprintln!("pinned OTP unavailable; or oracle excluded precisely");
        return;
    };
    assert_eq!(pinned, expected);
}

#[cfg(feature = "term-heap-kernel-migration")]
#[test]
fn selected_is_list_matches_pinned_otp_for_nil_cons_and_guard_routes() {
    let mut scenario = Scenario::new(FIXTURE);
    let mut actual = is_list_expression_cases()
        .into_iter()
        .map(|(argument, _)| scenario.run_etf("is_list_result", vec![argument]))
        .collect::<Vec<_>>();
    actual.extend(
        is_list_guard_cases()
            .into_iter()
            .map(|(argument, _)| scenario.run_etf("is_list_guard", vec![argument])),
    );

    let expected = expected_is_list_rows();
    assert_eq!(etf_list(actual), expected);
    let Some(pinned) = run_is_list_pinned_otp() else {
        eprintln!("pinned OTP unavailable; is_list oracle excluded precisely");
        return;
    };
    assert_eq!(pinned, expected);
}

#[cfg(feature = "term-heap-kernel-migration")]
#[test]
fn selected_is_record_two_and_three_match_pinned_otp_for_tuple_native_and_badarg_routes() {
    let mut scenario = Scenario::new(FIXTURE);
    let actual = scenario.run_etf("is_record_cases", vec![]);
    let expected = expected_is_record_rows();
    assert_eq!(actual, expected);
    let pinned = run_is_record_pinned_otp()
        .expect("the pinned OTP is required for the selected is_record/2,3 oracle");
    assert_eq!(pinned, expected);
}

#[cfg(feature = "term-heap-kernel-migration")]
#[test]
fn selected_is_integer_matches_pinned_otp_for_value_and_guard_routes() {
    let mut scenario = Scenario::new(FIXTURE);
    let mut actual = is_integer_expression_cases()
        .into_iter()
        .map(|(argument, _)| scenario.run_etf("is_integer_result", vec![argument]))
        .collect::<Vec<_>>();
    actual.extend(
        is_integer_guard_cases()
            .into_iter()
            .map(|argument| scenario.run_etf("is_integer_guard", vec![argument])),
    );

    let expected = expected_is_integer_rows();
    assert_eq!(etf_list(actual), expected);
    let Some(pinned) = run_is_integer_pinned_otp() else {
        eprintln!("pinned OTP unavailable; is_integer oracle excluded precisely");
        return;
    };
    assert_eq!(pinned, expected);
}

#[cfg(feature = "term-heap-kernel-migration")]
#[test]
fn selected_is_number_matches_pinned_otp_for_integer_float_and_guard_routes() {
    let mut scenario = Scenario::new(FIXTURE);
    let mut actual = is_number_expression_cases()
        .into_iter()
        .map(|(argument, _)| scenario.run_etf("is_number_result", vec![argument]))
        .collect::<Vec<_>>();
    actual.extend(
        is_number_guard_cases()
            .into_iter()
            .map(|(argument, _)| scenario.run_etf("is_number_guard", vec![argument])),
    );

    let expected = expected_is_number_rows();
    assert_eq!(etf_list(actual), expected);
    let Some(pinned) = run_is_number_pinned_otp() else {
        eprintln!("pinned OTP unavailable; is_number oracle excluded precisely");
        return;
    };
    assert_eq!(pinned, expected);
}

#[cfg(feature = "term-heap-kernel-migration")]
#[test]
fn selected_is_tuple_matches_pinned_otp_for_tuple_native_record_identity_and_guard_routes() {
    let mut scenario = Scenario::new(FIXTURE);
    let mut actual = is_tuple_expression_cases()
        .into_iter()
        .map(|(argument, _)| scenario.run_etf("is_tuple_result", vec![argument]))
        .collect::<Vec<_>>();
    actual.push(scenario.run_etf("is_tuple_native_record_result", vec![]));
    for function in ["is_tuple_fun_result", "is_tuple_pid_result"] {
        actual.push(scenario.run_etf(function, vec![]));
    }
    actual.extend(
        is_tuple_guard_cases()
            .into_iter()
            .map(|(argument, _)| scenario.run_etf("is_tuple_guard", vec![argument])),
    );

    let expected = expected_is_tuple_rows();
    assert_eq!(etf_list(actual), expected);
    let Some(pinned) = run_is_tuple_pinned_otp() else {
        eprintln!("pinned OTP unavailable; is_tuple oracle excluded precisely");
        return;
    };
    assert_eq!(pinned, expected);
}

#[cfg(feature = "term-heap-kernel-migration")]
#[test]
fn selected_list_to_atom_matches_pinned_otp_for_gc_call_errors_and_shared_table() {
    let mut scenario = Scenario::new(FIXTURE);
    assert!(
        scenario
            .scheduler
            .atom_table()
            .existing(LIST_TO_ATOM_REPEAT_NAME)
            .is_none(),
        "the repeated dynamic atom must not be preloaded before either create route",
    );
    let actual = list_to_atom_invocations()
        .into_iter()
        .map(|(function, argument)| scenario.run_etf(function, vec![argument]))
        .collect::<Vec<_>>();

    let repeated = Atom::from_utf8(LIST_TO_ATOM_REPEAT_NAME.as_bytes())
        .expect("valid repeated dynamic atom name");
    let published = scenario
        .scheduler
        .atom_table()
        .existing(LIST_TO_ATOM_REPEAT_NAME)
        .expect("the selected create route publishes into the scheduler's canonical table");
    assert_eq!(published.atom(), &repeated);

    let expected = expected_list_to_atom_rows();
    assert_eq!(etf_list(actual), expected);
    let pinned = run_list_to_atom_pinned_otp()
        .expect("the pinned OTP is required for the selected list_to_atom oracle");
    assert_eq!(pinned, expected);
}

#[cfg(feature = "term-heap-kernel-migration")]
#[test]
fn selected_is_binary_matches_pinned_otp_for_alignment_subbinaries_and_guards() {
    let mut scenario = Scenario::new(FIXTURE);
    let compound = compound_non_integer();
    let actual = etf_list(vec![
        scenario.run_etf("is_binary_result", vec![EtfTerm::Binary(vec![])]),
        scenario.run_etf("is_binary_result", vec![EtfTerm::Binary(vec![1, 2, 3])]),
        scenario.run_etf("is_binary_zero_sub_binary", vec![EtfTerm::Binary(vec![0])]),
        scenario.run_etf(
            "is_binary_unaligned_sub_binary",
            vec![EtfTerm::Binary(vec![0xd5, 0xa6])],
        ),
        scenario.run_etf("is_binary_bitstring_result", vec![is_binary_partial(3)]),
        scenario.run_etf("is_binary_bitstring_result", vec![is_binary_partial(9)]),
        scenario.run_etf("is_binary_result", vec![compound.clone()]),
        scenario.run_etf("is_binary_guard", vec![EtfTerm::Binary(vec![1, 2])]),
        scenario.run_etf("is_binary_guard", vec![is_binary_partial(3)]),
        scenario.run_etf("is_binary_guard", vec![compound]),
    ]);

    let expected = expected_is_binary_rows();
    assert_eq!(actual, expected);
    let Some(pinned) = run_is_binary_pinned_otp() else {
        eprintln!("pinned OTP unavailable; is_binary oracle excluded precisely");
        return;
    };
    assert_eq!(pinned, expected);
}

#[cfg(feature = "term-heap-kernel-migration")]
#[test]
fn selected_is_function_arity_matches_pinned_otp_for_funs_validation_and_guards() {
    let mut scenario = Scenario::new(FIXTURE);
    let compound = compound_non_integer();
    let actual = etf_list(vec![
        scenario.run_etf("is_function_local_result", vec![etf_integer(1)]),
        scenario.run_etf("is_function_local_result", vec![etf_integer(0)]),
        scenario.run_etf("is_function_external_result", vec![etf_integer(1)]),
        scenario.run_etf("is_function_external_result", vec![etf_integer(0)]),
        scenario.run_etf("is_function_local_result", vec![etf_integer(256)]),
        scenario.run_etf(
            "is_function_external_result",
            vec![etf_power_of_two(59, false)],
        ),
        scenario.run_etf(
            "is_function_local_result",
            vec![etf_power_of_two(80, false)],
        ),
        scenario.run_etf(
            "is_function_arity_result",
            vec![compound.clone(), etf_integer(1)],
        ),
        scenario.run_etf(
            "is_function_arity_result",
            vec![compound.clone(), etf_integer(-1)],
        ),
        scenario.run_etf(
            "is_function_arity_result",
            vec![compound.clone(), etf_negative_power_of_two_plus_low(59, 1)],
        ),
        scenario.run_etf(
            "is_function_arity_result",
            vec![compound.clone(), etf_power_of_two(80, true)],
        ),
        scenario.run_etf(
            "is_function_arity_result",
            vec![compound.clone(), etf_atom("not_an_arity")],
        ),
        scenario.run_etf("is_function_local_guard", vec![etf_integer(1)]),
        scenario.run_etf("is_function_local_guard", vec![etf_integer(0)]),
        scenario.run_etf("is_function_external_guard", vec![etf_integer(1)]),
        scenario.run_etf("is_function_external_guard", vec![etf_integer(0)]),
        scenario.run_etf(
            "is_function_arity_guard_probe",
            vec![compound.clone(), etf_power_of_two(59, false)],
        ),
        scenario.run_etf(
            "is_function_arity_guard_probe",
            vec![compound.clone(), etf_atom("not_an_arity")],
        ),
        scenario.run_etf("is_function_local_fixed_guard", vec![]),
        scenario.run_etf("is_function_arity_fixed_guard", vec![compound]),
    ]);

    let expected = expected_is_function_arity_rows();
    assert_eq!(actual, expected);
    let Some(pinned) = run_is_function_arity_pinned_otp() else {
        eprintln!("pinned OTP unavailable; is_function/2 oracle excluded precisely");
        return;
    };
    assert_eq!(pinned, expected);
}

#[cfg(feature = "term-heap-kernel-migration")]
#[test]
fn selected_is_integer_range_matches_pinned_otp_for_bounds_badarg_and_guards() {
    let mut scenario = Scenario::new(FIXTURE);
    let mut actual = is_integer_range_cases()
        .into_iter()
        .map(|(value, lower, upper, _)| {
            scenario.run_etf("is_integer_range_result", vec![value, lower, upper])
        })
        .collect::<Vec<_>>();
    actual.extend(
        is_integer_range_badarg_cases()
            .into_iter()
            .map(|(value, lower, upper)| {
                scenario.run_etf("is_integer_range_result", vec![value, lower, upper])
            }),
    );
    actual.extend(
        is_integer_range_guard_cases()
            .into_iter()
            .map(|(value, lower, upper, _)| {
                scenario.run_etf("is_integer_range_guard", vec![value, lower, upper])
            }),
    );

    let expected = expected_is_integer_range_rows();
    assert_eq!(etf_list(actual), expected);
    let Some(pinned) = run_is_integer_range_pinned_otp() else {
        eprintln!("pinned OTP unavailable; is_integer/3 oracle excluded precisely");
        return;
    };
    assert_eq!(pinned, expected);
}

#[cfg(feature = "term-heap-kernel-migration")]
#[test]
fn selected_is_atom_matches_pinned_otp_for_value_and_guard_routes() {
    let mut scenario = Scenario::new(FIXTURE);
    let mut actual = is_atom_expression_cases()
        .into_iter()
        .map(|(argument, _)| scenario.run_etf("is_atom_result", vec![argument]))
        .collect::<Vec<_>>();
    actual.extend(
        is_atom_guard_cases()
            .into_iter()
            .map(|(argument, _)| scenario.run_etf("is_atom_guard", vec![argument])),
    );

    let expected = expected_is_atom_rows();
    assert_eq!(etf_list(actual), expected);
    let Some(pinned) = run_is_atom_pinned_otp() else {
        eprintln!("pinned OTP unavailable; is_atom oracle excluded precisely");
        return;
    };
    assert_eq!(pinned, expected);
}

#[cfg(feature = "term-heap-kernel-migration")]
#[test]
fn selected_is_boolean_matches_pinned_otp_for_value_and_guard_routes() {
    let mut scenario = Scenario::new(FIXTURE);
    let mut actual = is_boolean_expression_cases()
        .into_iter()
        .map(|(argument, _)| scenario.run_etf("is_boolean_result", vec![argument]))
        .collect::<Vec<_>>();
    actual.extend(
        is_boolean_guard_cases()
            .into_iter()
            .map(|(argument, _)| scenario.run_etf("is_boolean_guard", vec![argument])),
    );

    let expected = expected_is_boolean_rows();
    assert_eq!(etf_list(actual), expected);
    let Some(pinned) = run_is_boolean_pinned_otp() else {
        eprintln!("pinned OTP unavailable; is_boolean oracle excluded precisely");
        return;
    };
    assert_eq!(pinned, expected);
}

#[cfg(feature = "term-heap-kernel-migration")]
#[test]
fn selected_abs_matches_pinned_otp_for_numeric_badarg_and_guards() {
    let mut scenario = Scenario::new(FIXTURE);
    let mut actual = abs_expression_cases()
        .into_iter()
        .map(|(argument, _)| scenario.run_etf("abs_result", vec![argument]))
        .collect::<Vec<_>>();
    for (index, argument) in [(10, "+0.0"), (11, "-0.0")] {
        assert_eq!(
            actual.get(index),
            Some(&etf_ok(etf_float(0.0))),
            "abs({argument}) must return the bit-exact positive-zero float",
        );
    }
    let invalid = compound_non_integer();
    actual.push(scenario.run_etf("abs_result", vec![invalid.clone()]));
    actual.push(scenario.run_etf(
        "abs_guard",
        vec![etf_power_of_two(100, true), etf_power_of_two(100, false)],
    ));
    actual.push(scenario.run_etf("abs_guard", vec![invalid, etf_integer(0)]));

    let expected = expected_abs_rows();
    assert_eq!(etf_list(actual), expected);
    let Some(pinned) = run_abs_pinned_otp() else {
        eprintln!("pinned OTP unavailable; abs oracle excluded precisely");
        return;
    };
    assert_eq!(pinned, expected);
}

#[cfg(feature = "term-heap-kernel-migration")]
#[test]
fn selected_abs_matches_pinned_otp_at_the_maximum_bignum_boundary() {
    let mut scenario = Scenario::new(FIXTURE);
    let actual = etf_list(vec![
        scenario.run_etf("abs_result", vec![etf_max_bignum(false)]),
        scenario.run_etf("abs_result", vec![etf_max_bignum(true)]),
    ]);
    let expected = expected_abs_max_rows();
    assert_eq!(actual, expected);
    let Some(pinned) = run_abs_max_pinned_otp() else {
        eprintln!("pinned OTP unavailable; maximum-width abs oracle excluded precisely");
        return;
    };
    assert_eq!(pinned, expected);
}

#[cfg(feature = "term-heap-kernel-migration")]
#[test]
fn selected_float_matches_pinned_otp_for_identity_rounding_overflow_badarg_and_guards() {
    let mut scenario = Scenario::new(FIXTURE);
    let mut actual = float_expression_cases()
        .into_iter()
        .map(|(argument, _)| scenario.run_etf("float_result", vec![argument]))
        .collect::<Vec<_>>();
    assert_ok_float_bits(&actual[1], -0.0, "selected float(-0.0)");
    let compound = compound_non_integer();
    actual.push(scenario.run_etf("float_result", vec![etf_power_of_two(1024, false)]));
    actual.push(scenario.run_etf("float_result", vec![etf_power_of_two(1024, true)]));
    actual.push(scenario.run_etf("float_result", vec![etf_atom("not_number")]));
    actual.push(scenario.run_etf("float_result", vec![compound.clone()]));
    actual.push(scenario.run_etf(
        "float_guard",
        vec![
            etf_float_limb_rounding_integer(false),
            etf_float(f64::from_bits(0x4730_0000_0000_0000)),
        ],
    ));
    actual.push(scenario.run_etf("float_guard", vec![etf_float(-0.0), etf_float(-0.0)]));
    actual.push(scenario.run_etf(
        "float_guard",
        vec![etf_power_of_two(1024, false), etf_float(0.0)],
    ));
    actual.push(scenario.run_etf("float_guard", vec![compound, etf_float(0.0)]));

    let expected = expected_float_rows();
    assert_eq!(etf_list(actual), expected);
    let Some(pinned) = run_float_pinned_otp() else {
        eprintln!("pinned OTP unavailable; float oracle excluded precisely");
        return;
    };
    assert_ok_float_bits(&etf_list_rows(&pinned)[1], -0.0, "pinned OTP float(-0.0)");
    assert_eq!(pinned, expected);
}

#[cfg(feature = "term-heap-kernel-migration")]
#[test]
fn selected_floor_matches_pinned_otp_for_numbers_badarg_and_guards() {
    let mut scenario = Scenario::new(FIXTURE);
    let mut actual = floor_expression_cases()
        .into_iter()
        .map(|(argument, _)| scenario.run_etf("floor_result", vec![argument]))
        .collect::<Vec<_>>();
    let invalid = compound_non_integer();
    actual.push(scenario.run_etf("floor_result", vec![invalid.clone()]));
    actual.push(scenario.run_etf("floor_guard", vec![etf_float(-1.5), etf_integer(-2)]));
    actual.push(scenario.run_etf(
        "floor_guard",
        vec![etf_power_of_two(100, false), etf_power_of_two(100, false)],
    ));
    actual.push(scenario.run_etf(
        "floor_guard",
        vec![etf_float(-0.500_000_000_000_000_1), etf_integer(-1)],
    ));
    actual.push(scenario.run_etf("floor_guard", vec![etf_float(1.5), etf_integer(2)]));
    actual.push(scenario.run_etf("floor_guard", vec![invalid, etf_integer(0)]));

    let expected = expected_floor_rows();
    assert_eq!(etf_list(actual), expected);
    let Some(pinned) = run_floor_pinned_otp() else {
        eprintln!("pinned OTP unavailable; floor oracle excluded precisely");
        return;
    };
    assert_eq!(pinned, expected);
}

#[cfg(feature = "term-heap-kernel-migration")]
#[test]
fn selected_floor_preserves_maximum_bignum_identity() {
    let mut scenario = Scenario::new(FIXTURE);
    let actual = etf_list(vec![
        scenario.run_etf("floor_result", vec![etf_max_bignum(false)]),
        scenario.run_etf("floor_result", vec![etf_max_bignum(true)]),
    ]);
    let expected = expected_floor_max_rows();
    assert_eq!(actual, expected);
    let Some(pinned) = run_floor_max_pinned_otp() else {
        eprintln!("pinned OTP unavailable; maximum-width floor oracle excluded precisely");
        return;
    };
    assert_eq!(pinned, expected);
}

#[cfg(feature = "term-heap-kernel-migration")]
#[test]
fn selected_trunc_matches_pinned_otp_for_numbers_badarg_and_guards() {
    let mut scenario = Scenario::new(FIXTURE);
    let mut actual = trunc_expression_cases()
        .into_iter()
        .map(|(argument, _)| scenario.run_etf("trunc_result", vec![argument]))
        .collect::<Vec<_>>();
    let invalid = compound_non_integer();
    actual.push(scenario.run_etf("trunc_result", vec![invalid.clone()]));
    actual.push(scenario.run_etf("trunc_guard", vec![etf_float(-1.5), etf_integer(-1)]));
    actual.push(scenario.run_etf(
        "trunc_guard",
        vec![etf_power_of_two(100, false), etf_power_of_two(100, false)],
    ));
    actual.push(scenario.run_etf(
        "trunc_guard",
        vec![etf_float(0.999_999_999_999_999_9), etf_integer(0)],
    ));
    actual.push(scenario.run_etf("trunc_guard", vec![etf_float(-1.5), etf_integer(-2)]));
    actual.push(scenario.run_etf("trunc_guard", vec![invalid, etf_integer(0)]));

    let expected = expected_trunc_rows();
    assert_eq!(etf_list(actual), expected);
    let Some(pinned) = run_trunc_pinned_otp() else {
        eprintln!("pinned OTP unavailable; trunc oracle excluded precisely");
        return;
    };
    assert_eq!(pinned, expected);
}

#[cfg(feature = "term-heap-kernel-migration")]
#[test]
fn selected_trunc_preserves_maximum_bignum_identity() {
    let mut scenario = Scenario::new(FIXTURE);
    let actual = etf_list(vec![
        scenario.run_etf("trunc_result", vec![etf_max_bignum(false)]),
        scenario.run_etf("trunc_result", vec![etf_max_bignum(true)]),
    ]);
    let expected = expected_trunc_max_rows();
    assert_eq!(actual, expected);
    let Some(pinned) = run_trunc_max_pinned_otp() else {
        eprintln!("pinned OTP unavailable; maximum-width trunc oracle excluded precisely");
        return;
    };
    assert_eq!(pinned, expected);
}

#[cfg(feature = "term-heap-kernel-migration")]
#[test]
fn selected_round_matches_pinned_otp_for_numbers_badarg_and_guards() {
    let mut scenario = Scenario::new(FIXTURE);
    let mut actual = round_expression_cases()
        .into_iter()
        .map(|(argument, _)| scenario.run_etf("round_result", vec![argument]))
        .collect::<Vec<_>>();
    let invalid = compound_non_integer();
    actual.push(scenario.run_etf("round_result", vec![invalid.clone()]));
    actual.push(scenario.run_etf("round_guard", vec![etf_float(-1.5), etf_integer(-2)]));
    actual.push(scenario.run_etf(
        "round_guard",
        vec![etf_power_of_two(100, false), etf_power_of_two(100, false)],
    ));
    actual.push(scenario.run_etf("round_guard", vec![invalid, etf_integer(0)]));

    let expected = expected_round_rows();
    assert_eq!(etf_list(actual), expected);
    let Some(pinned) = run_round_pinned_otp() else {
        eprintln!("pinned OTP unavailable; round oracle excluded precisely");
        return;
    };
    assert_eq!(pinned, expected);
}

#[cfg(feature = "term-heap-kernel-migration")]
#[test]
fn selected_round_preserves_maximum_bignum_identity() {
    let mut scenario = Scenario::new(FIXTURE);
    let actual = etf_list(vec![
        scenario.run_etf("round_result", vec![etf_max_bignum(false)]),
        scenario.run_etf("round_result", vec![etf_max_bignum(true)]),
    ]);
    let expected = expected_round_max_rows();
    assert_eq!(actual, expected);
    let Some(pinned) = run_round_max_pinned_otp() else {
        eprintln!("pinned OTP unavailable; maximum-width round oracle excluded precisely");
        return;
    };
    assert_eq!(pinned, expected);
}

#[cfg(feature = "term-heap-kernel-migration")]
#[test]
fn selected_unary_minus_matches_pinned_otp_for_numeric_badarith_and_guards() {
    let mut scenario = Scenario::new(FIXTURE);
    let mut actual = neg_expression_cases()
        .into_iter()
        .map(|(argument, _)| scenario.run_etf("neg_result", vec![argument]))
        .collect::<Vec<_>>();
    assert_eq!(
        actual.get(13),
        Some(&etf_ok(etf_float(-0.0))),
        "unary minus must flip positive zero's IEEE sign bit",
    );
    assert_eq!(
        actual.get(14),
        Some(&etf_ok(etf_float(0.0))),
        "unary minus must clear negative zero's IEEE sign bit",
    );
    let invalid = compound_non_integer();
    actual.push(scenario.run_etf("neg_result", vec![invalid.clone()]));
    actual.push(scenario.run_etf(
        "neg_guard",
        vec![etf_power_of_two(100, true), etf_power_of_two(100, false)],
    ));
    actual.push(scenario.run_etf("neg_guard", vec![invalid, etf_integer(0)]));

    let expected = expected_neg_rows();
    assert_eq!(etf_list(actual), expected);
    let Some(pinned) = run_neg_pinned_otp() else {
        eprintln!("pinned OTP unavailable; unary minus oracle excluded precisely");
        return;
    };
    assert_eq!(pinned, expected);
}

#[cfg(feature = "term-heap-kernel-migration")]
#[test]
fn selected_unary_minus_matches_pinned_otp_at_the_maximum_bignum_boundary() {
    let mut scenario = Scenario::new(FIXTURE);
    let actual = etf_list(vec![
        scenario.run_etf("neg_result", vec![etf_max_bignum(false)]),
        scenario.run_etf("neg_result", vec![etf_max_bignum(true)]),
    ]);
    let expected = expected_neg_max_rows();
    assert_eq!(actual, expected);
    let Some(pinned) = run_neg_max_pinned_otp() else {
        eprintln!("pinned OTP unavailable; maximum-width unary minus oracle excluded precisely");
        return;
    };
    assert_eq!(pinned, expected);
}

#[cfg(feature = "term-heap-kernel-migration")]
#[test]
fn selected_bnot_matches_pinned_otp_for_signed_bignums_badarith_and_guards() {
    let mut scenario = Scenario::new(FIXTURE);
    let mut actual = bnot_expression_cases()
        .into_iter()
        .map(|(argument, _)| scenario.run_etf("bnot_result", vec![argument]))
        .collect::<Vec<_>>();
    let invalid = compound_non_integer();
    actual.push(scenario.run_etf("bnot_result", vec![invalid.clone()]));
    actual.push(scenario.run_etf("bnot_result", vec![etf_float(1.0)]));
    actual.push(scenario.run_etf(
        "bnot_guard",
        vec![etf_power_of_two(100, true), etf_power_of_two_minus_one(100)],
    ));
    actual.push(scenario.run_etf("bnot_guard", vec![invalid, etf_integer(0)]));

    let expected = expected_bnot_rows();
    assert_eq!(etf_list(actual), expected);
    let Some(pinned) = run_bnot_pinned_otp() else {
        eprintln!("pinned OTP unavailable; bnot oracle excluded precisely");
        return;
    };
    assert_eq!(pinned, expected);
}

#[cfg(feature = "term-heap-kernel-migration")]
#[test]
fn selected_bnot_matches_pinned_otp_at_the_maximum_bignum_boundary() {
    let mut scenario = Scenario::new(FIXTURE);
    let max = etf_max_bignum(false);
    let actual = etf_list(vec![
        scenario.run_etf("bnot_max_result", vec![max.clone()]),
        scenario.run_etf("bnot_max_result", vec![etf_max_bignum(true)]),
        scenario.run_etf("bnot_guard", vec![max, etf_integer(0)]),
    ]);
    let expected = expected_bnot_max_rows();
    assert_eq!(actual, expected);
    let Some(pinned) = run_bnot_max_pinned_otp() else {
        eprintln!("pinned OTP unavailable; maximum-width bnot oracle excluded precisely");
        return;
    };
    assert_eq!(pinned, expected);
}

#[cfg(feature = "term-heap-kernel-migration")]
#[test]
fn selected_band_matches_pinned_otp_for_signed_bignums_badarith_and_guards() {
    let mut scenario = Scenario::new(FIXTURE);
    let mut actual = band_expression_cases()
        .into_iter()
        .map(|(left, right, _)| scenario.run_etf("band_result", vec![left, right]))
        .collect::<Vec<_>>();
    let invalid = compound_non_integer();
    actual.push(scenario.run_etf("band_result", vec![invalid.clone(), etf_integer(7)]));
    actual.push(scenario.run_etf("band_result", vec![etf_integer(7), invalid.clone()]));
    actual.push(scenario.run_etf(
        "band_result",
        vec![
            EtfTerm::Float(erly_etf::EtfFloat::try_from(1.0).expect("finite fixture float")),
            etf_integer(7),
        ],
    ));
    actual.push(scenario.run_etf(
        "band_guard",
        vec![
            etf_power_of_two(100, true),
            etf_power_of_two_plus_low(100, 255),
            etf_power_of_two(100, false),
        ],
    ));
    actual.push(scenario.run_etf("band_guard", vec![invalid, etf_integer(7), etf_integer(0)]));

    let expected = etf_list(expected_band_rows());
    assert_eq!(etf_list(actual), expected);
    let Some(pinned) = run_band_pinned_otp() else {
        eprintln!("pinned OTP unavailable; band oracle excluded precisely");
        return;
    };
    assert_eq!(pinned, expected);
}

#[cfg(feature = "term-heap-kernel-migration")]
#[test]
fn selected_bor_matches_pinned_otp_for_signed_bignums_badarith_and_guards() {
    let mut scenario = Scenario::new(FIXTURE);
    let mut actual = bor_expression_cases()
        .into_iter()
        .map(|(left, right, _)| scenario.run_etf("bor_result", vec![left, right]))
        .collect::<Vec<_>>();
    let invalid = compound_non_integer();
    let float = etf_float(1.0);
    actual.push(scenario.run_etf("bor_result", vec![invalid.clone(), etf_integer(7)]));
    actual.push(scenario.run_etf("bor_result", vec![etf_integer(7), invalid.clone()]));
    actual.push(scenario.run_etf("bor_result", vec![float.clone(), etf_integer(7)]));
    actual.push(scenario.run_etf("bor_result", vec![etf_integer(7), float]));
    actual.push(scenario.run_etf(
        "bor_guard",
        vec![
            etf_power_of_two(100, false),
            etf_integer(255),
            etf_power_of_two_plus_low(100, 255),
        ],
    ));
    actual.push(scenario.run_etf("bor_guard", vec![invalid, etf_integer(7), etf_integer(0)]));

    let expected = expected_bor_rows();
    assert_eq!(etf_list(actual), expected);
    let Some(pinned) = run_bor_pinned_otp() else {
        eprintln!("pinned OTP unavailable; bor oracle excluded precisely");
        return;
    };
    assert_eq!(pinned, expected);
}

#[cfg(feature = "term-heap-kernel-migration")]
#[test]
fn selected_bor_matches_pinned_otp_at_the_maximum_bignum_boundary() {
    let mut scenario = Scenario::new(FIXTURE);
    let actual = etf_list(vec![
        scenario.run_etf("bor_result", vec![etf_max_bignum(false), etf_integer(0)]),
        scenario.run_etf("bor_result", vec![etf_max_bignum(true), etf_integer(0)]),
        scenario.run_etf("bor_result", vec![etf_max_bignum(false), etf_integer(-1)]),
    ]);
    let expected = expected_bor_max_rows();
    assert_eq!(actual, expected);
    let Some(pinned) = run_bor_max_pinned_otp() else {
        eprintln!("pinned OTP unavailable; maximum-width bor oracle excluded precisely");
        return;
    };
    assert_eq!(pinned, expected);
}

#[cfg(feature = "term-heap-kernel-migration")]
#[test]
fn selected_bsl_matches_pinned_otp_for_signed_boxed_badarith_and_guards() {
    let mut scenario = Scenario::new(FIXTURE);
    let mut actual = bsl_expression_cases()
        .into_iter()
        .map(|(left, right, _)| scenario.run_etf("bsl_result", vec![left, right]))
        .collect::<Vec<_>>();
    let huge_positive = etf_power_of_two(100, false);
    let otp_boxed = etf_power_of_two(59, false);
    let invalid = compound_non_integer();
    let float = etf_float(1.0);
    actual.push(scenario.run_etf("bsl_result", vec![etf_integer(1), otp_boxed]));
    actual.push(scenario.run_etf("bsl_result", vec![etf_integer(1), huge_positive.clone()]));
    actual.push(scenario.run_etf("bsl_result", vec![invalid.clone(), huge_positive]));
    actual.push(scenario.run_etf("bsl_result", vec![invalid.clone(), etf_integer(7)]));
    actual.push(scenario.run_etf("bsl_result", vec![etf_integer(7), invalid.clone()]));
    actual.push(scenario.run_etf("bsl_result", vec![float.clone(), etf_integer(7)]));
    actual.push(scenario.run_etf("bsl_result", vec![etf_integer(7), float]));
    actual.push(scenario.run_etf(
        "bsl_guard",
        vec![
            etf_power_of_two(100, true),
            etf_integer(-50),
            etf_power_of_two(50, true),
        ],
    ));
    actual.push(scenario.run_etf("bsl_guard", vec![invalid, etf_integer(7), etf_integer(0)]));
    actual.push(scenario.run_etf(
        "bsl_guard",
        vec![
            etf_integer(1),
            etf_integer(OTP_MAX_BIGNUM_BITS as i32),
            etf_integer(0),
        ],
    ));

    let expected = expected_bsl_rows();
    assert_eq!(etf_list(actual), expected);
    let Some(pinned) = run_bsl_pinned_otp() else {
        eprintln!("pinned OTP unavailable; bsl oracle excluded precisely");
        return;
    };
    assert_eq!(pinned, expected);
}

#[cfg(feature = "term-heap-kernel-migration")]
#[test]
fn selected_bsl_rejects_results_beyond_the_otp_bignum_width() {
    let mut scenario = Scenario::new(FIXTURE);
    let actual = etf_list(vec![
        scenario.run_etf(
            "bsl_max_result",
            vec![etf_integer(1), etf_integer(OTP_MAX_BIGNUM_BITS as i32)],
        ),
        scenario.run_etf(
            "bsl_max_result",
            vec![etf_max_bignum(false), etf_integer(1)],
        ),
        scenario.run_etf(
            "bsl_max_result",
            vec![
                etf_integer(3),
                etf_integer((OTP_MAX_BIGNUM_BITS - 1) as i32),
            ],
        ),
    ]);
    let expected = expected_bsl_width_limit_rows();
    assert_eq!(actual, expected);
    let Some(pinned) = run_bsl_width_limit_pinned_otp() else {
        eprintln!("pinned OTP unavailable; bsl width-limit oracle excluded precisely");
        return;
    };
    assert_eq!(pinned, expected);
}

#[cfg(feature = "term-heap-kernel-migration")]
#[test]
fn selected_bsl_matches_pinned_otp_at_the_maximum_bignum_boundary() {
    let mut scenario = Scenario::new(FIXTURE);
    let max_count = etf_integer(OTP_MAX_BIGNUM_BITS as i32);
    let accepted_count = etf_integer((OTP_MAX_BIGNUM_BITS - 1) as i32);
    let actual = etf_list(vec![
        scenario.run_etf("bsl_result", vec![etf_integer(1), accepted_count.clone()]),
        scenario.run_etf("bsl_result", vec![etf_max_bignum(false), etf_integer(0)]),
        scenario.run_etf("bsl_result", vec![etf_integer(-1), accepted_count]),
        scenario.run_etf("bsl_max_result", vec![etf_integer(-1), max_count.clone()]),
        scenario.run_etf("bsl_guard", vec![etf_integer(1), max_count, etf_integer(0)]),
    ]);
    let expected = expected_bsl_max_rows();
    assert_eq!(actual, expected);
    let Some(pinned) = run_bsl_max_pinned_otp() else {
        eprintln!("pinned OTP unavailable; maximum-width bsl oracle excluded precisely");
        return;
    };
    assert_eq!(pinned, expected);
}

#[cfg(feature = "term-heap-kernel-migration")]
#[test]
fn selected_bsr_matches_pinned_otp_for_signed_boxed_badarith_and_guards() {
    let mut scenario = Scenario::new(FIXTURE);
    let mut actual = bsr_expression_cases()
        .into_iter()
        .map(|(left, right, _)| scenario.run_etf("bsr_result", vec![left, right]))
        .collect::<Vec<_>>();
    let huge_negative = etf_power_of_two(100, true);
    let otp_boxed_negative = etf_negative_power_of_two_plus_low(59, 1);
    let invalid = compound_non_integer();
    let float = etf_float(1.0);
    actual.push(scenario.run_etf(
        "bsr_result",
        vec![etf_integer(1), otp_boxed_negative.clone()],
    ));
    actual.push(scenario.run_etf("bsr_result", vec![etf_integer(1), huge_negative.clone()]));
    actual.push(scenario.run_etf("bsr_result", vec![invalid.clone(), otp_boxed_negative]));
    actual.push(scenario.run_etf("bsr_result", vec![etf_integer(7), invalid.clone()]));
    actual.push(scenario.run_etf("bsr_result", vec![float.clone(), etf_integer(7)]));
    actual.push(scenario.run_etf("bsr_result", vec![etf_integer(7), float]));
    actual.push(scenario.run_etf(
        "bsr_guard",
        vec![
            etf_power_of_two(100, true),
            etf_integer(50),
            etf_power_of_two(50, true),
        ],
    ));
    actual.push(scenario.run_etf("bsr_guard", vec![invalid, etf_integer(7), etf_integer(0)]));
    actual.push(scenario.run_etf(
        "bsr_guard",
        vec![etf_integer(1), huge_negative, etf_integer(0)],
    ));

    let expected = expected_bsr_rows();
    assert_eq!(etf_list(actual), expected);
    let Some(pinned) = run_bsr_pinned_otp() else {
        eprintln!("pinned OTP unavailable; bsr oracle excluded precisely");
        return;
    };
    assert_eq!(pinned, expected);
}

#[cfg(feature = "term-heap-kernel-migration")]
#[test]
fn selected_bsr_matches_pinned_otp_at_the_maximum_bignum_boundary() {
    let mut scenario = Scenario::new(FIXTURE);
    let accepted_count = etf_integer(-((OTP_MAX_BIGNUM_BITS - 1) as i32));
    let actual = etf_list(vec![
        scenario.run_etf("bsr_result", vec![etf_integer(1), accepted_count.clone()]),
        scenario.run_etf("bsr_result", vec![etf_integer(-1), accepted_count.clone()]),
        scenario.run_etf("bsr_result", vec![etf_max_bignum(false), etf_integer(0)]),
        scenario.run_etf(
            "bsr_max_result",
            vec![etf_integer(1), etf_integer(-(OTP_MAX_BIGNUM_BITS as i32))],
        ),
        scenario.run_etf("bsr_max_result", vec![etf_integer(3), accepted_count]),
        scenario.run_etf(
            "bsr_max_result",
            vec![etf_max_bignum(false), etf_integer(-1)],
        ),
        scenario.run_etf(
            "bsr_guard",
            vec![
                etf_integer(1),
                etf_integer(-(OTP_MAX_BIGNUM_BITS as i32)),
                etf_integer(0),
            ],
        ),
    ]);
    let expected = expected_bsr_max_rows();
    assert_eq!(actual, expected);
    let Some(pinned) = run_bsr_max_pinned_otp() else {
        eprintln!("pinned OTP unavailable; maximum-width bsr oracle excluded precisely");
        return;
    };
    assert_eq!(pinned, expected);
}

#[cfg(feature = "term-heap-kernel-migration")]
#[test]
fn selected_bxor_matches_pinned_otp_for_signed_bignums_badarith_and_guards() {
    let mut scenario = Scenario::new(FIXTURE);
    let mut actual = bxor_expression_cases()
        .into_iter()
        .map(|(left, right, _)| scenario.run_etf("bxor_result", vec![left, right]))
        .collect::<Vec<_>>();
    let invalid = compound_non_integer();
    actual.push(scenario.run_etf("bxor_result", vec![invalid.clone(), etf_integer(7)]));
    actual.push(scenario.run_etf("bxor_result", vec![etf_integer(7), invalid.clone()]));
    actual.push(scenario.run_etf(
        "bxor_result",
        vec![
            EtfTerm::Float(erly_etf::EtfFloat::try_from(1.0).expect("finite fixture float")),
            etf_integer(7),
        ],
    ));
    actual.push(scenario.run_etf(
        "bxor_guard",
        vec![
            etf_power_of_two(100, true),
            etf_power_of_two(100, false),
            etf_power_of_two(101, true),
        ],
    ));
    actual.push(scenario.run_etf("bxor_guard", vec![invalid, etf_integer(7), etf_integer(0)]));

    let expected = etf_list(expected_bxor_rows());
    assert_eq!(etf_list(actual), expected);
    let Some(pinned) = run_bxor_pinned_otp() else {
        eprintln!("pinned OTP unavailable; bxor oracle excluded precisely");
        return;
    };
    assert_eq!(pinned, expected);
}

#[cfg(feature = "term-heap-kernel-migration")]
#[test]
fn selected_bxor_matches_pinned_otp_at_the_maximum_bignum_boundary() {
    let mut scenario = Scenario::new(FIXTURE);
    let actual = etf_list(vec![
        scenario.run_etf(
            "bxor_max_result",
            vec![etf_max_bignum(false), etf_integer(-1)],
        ),
        scenario.run_etf("bxor_result", vec![etf_max_bignum(true), etf_integer(-1)]),
        scenario.run_etf(
            "bxor_guard",
            vec![etf_max_bignum(false), etf_integer(-1), etf_integer(0)],
        ),
    ]);
    let expected = expected_bxor_max_rows();
    assert_eq!(actual, expected);
    let Some(pinned) = run_bxor_max_pinned_otp() else {
        eprintln!("pinned OTP unavailable; maximum-width bxor oracle excluded precisely");
        return;
    };
    assert_eq!(pinned, expected);
}

#[cfg(feature = "term-heap-kernel-migration")]
#[test]
fn selected_div_matches_pinned_otp_for_signed_bignums_badarith_and_guards() {
    let mut scenario = Scenario::new(FIXTURE);
    let mut actual = div_expression_cases()
        .into_iter()
        .map(|(left, right, _)| scenario.run_etf("div_result", vec![left, right]))
        .collect::<Vec<_>>();
    let invalid = compound_non_integer();
    let float = etf_float(1.0);
    actual.push(scenario.run_etf("div_result", vec![invalid.clone(), etf_integer(2)]));
    actual.push(scenario.run_etf("div_result", vec![etf_integer(7), invalid.clone()]));
    actual.push(scenario.run_etf("div_result", vec![float.clone(), etf_integer(2)]));
    actual.push(scenario.run_etf("div_result", vec![etf_integer(7), float]));
    actual.push(scenario.run_etf("div_result", vec![etf_integer(7), etf_integer(0)]));
    actual.push(scenario.run_etf(
        "div_guard",
        vec![etf_integer(-7), etf_integer(2), etf_integer(-3)],
    ));
    actual.push(scenario.run_etf(
        "div_guard",
        vec![etf_integer(7), etf_integer(0), etf_integer(0)],
    ));
    actual.push(scenario.run_etf("div_guard", vec![invalid, etf_integer(2), etf_integer(0)]));

    let expected = expected_div_rows();
    assert_eq!(etf_list(actual), expected);
    let Some(pinned) = run_div_pinned_otp() else {
        eprintln!("pinned OTP unavailable; div oracle excluded precisely");
        return;
    };
    assert_eq!(pinned, expected);
}

#[cfg(feature = "term-heap-kernel-migration")]
#[test]
fn selected_div_matches_pinned_otp_at_the_maximum_bignum_boundary() {
    let mut scenario = Scenario::new(FIXTURE);
    let max = etf_max_bignum(false);
    let negative_max = etf_max_bignum(true);
    let actual = etf_list(vec![
        scenario.run_etf("div_result", vec![max.clone(), etf_integer(1)]),
        scenario.run_etf("div_result", vec![max.clone(), etf_integer(-1)]),
        scenario.run_etf("div_result", vec![negative_max.clone(), etf_integer(1)]),
        scenario.run_etf("div_result", vec![negative_max, etf_integer(-1)]),
        scenario.run_etf("div_result", vec![max.clone(), max.clone()]),
        scenario.run_etf("div_max_result", vec![max, etf_integer(0)]),
    ]);
    let expected = expected_div_max_rows();
    assert_eq!(actual, expected);
    let Some(pinned) = run_div_max_pinned_otp() else {
        eprintln!("pinned OTP unavailable; maximum-width div oracle excluded precisely");
        return;
    };
    assert_eq!(pinned, expected);
}

#[cfg(feature = "term-heap-kernel-migration")]
#[test]
fn selected_rem_matches_pinned_otp_for_signed_bignums_badarith_and_guards() {
    let mut scenario = Scenario::new(FIXTURE);
    let mut actual = rem_expression_cases()
        .into_iter()
        .map(|(left, right, _)| scenario.run_etf("rem_result", vec![left, right]))
        .collect::<Vec<_>>();
    let invalid = compound_non_integer();
    let float = etf_float(1.0);
    actual.push(scenario.run_etf("rem_result", vec![invalid.clone(), etf_integer(2)]));
    actual.push(scenario.run_etf("rem_result", vec![etf_integer(7), invalid.clone()]));
    actual.push(scenario.run_etf("rem_result", vec![float.clone(), etf_integer(2)]));
    actual.push(scenario.run_etf("rem_result", vec![etf_integer(7), float]));
    actual.push(scenario.run_etf("rem_result", vec![invalid.clone(), etf_integer(0)]));
    actual.push(scenario.run_etf(
        "rem_result",
        vec![etf_power_of_two(200, false), etf_integer(0)],
    ));
    actual.push(scenario.run_etf(
        "rem_guard",
        vec![etf_integer(-7), etf_integer(3), etf_integer(-1)],
    ));
    actual.push(scenario.run_etf(
        "rem_guard",
        vec![etf_integer(7), etf_integer(0), etf_integer(0)],
    ));
    actual.push(scenario.run_etf("rem_guard", vec![invalid, etf_integer(2), etf_integer(0)]));

    let expected = expected_rem_rows();
    assert_eq!(etf_list(actual), expected);
    let Some(pinned) = run_rem_pinned_otp() else {
        eprintln!("pinned OTP unavailable; rem oracle excluded precisely");
        return;
    };
    assert_eq!(pinned, expected);
}

#[cfg(feature = "term-heap-kernel-migration")]
#[test]
fn selected_rem_matches_pinned_otp_at_the_maximum_bignum_boundary() {
    let mut scenario = Scenario::new(FIXTURE);
    let max = etf_max_bignum(false);
    let negative_max = etf_max_bignum(true);
    let max_minus_one = etf_max_bignum_minus_one();
    let actual = etf_list(vec![
        scenario.run_etf("rem_result", vec![max.clone(), etf_integer(1)]),
        scenario.run_etf("rem_result", vec![max.clone(), etf_integer(-1)]),
        scenario.run_etf("rem_result", vec![negative_max.clone(), etf_integer(1)]),
        scenario.run_etf("rem_result", vec![negative_max.clone(), etf_integer(-1)]),
        scenario.run_etf("rem_result", vec![max.clone(), max_minus_one.clone()]),
        scenario.run_etf("rem_result", vec![negative_max, max_minus_one]),
        scenario.run_etf("rem_result", vec![max.clone(), max.clone()]),
        scenario.run_etf("rem_max_result", vec![max, etf_integer(0)]),
    ]);
    let expected = expected_rem_max_rows();
    assert_eq!(actual, expected);
    let Some(pinned) = run_rem_max_pinned_otp() else {
        eprintln!("pinned OTP unavailable; maximum-width rem oracle excluded precisely");
        return;
    };
    assert_eq!(pinned, expected);
}

#[cfg(feature = "term-heap-kernel-migration")]
#[test]
fn selected_is_map_key_matches_pinned_otp_for_exact_keys_badmap_and_guards() {
    let mut scenario = Scenario::new(FIXTURE);
    let mut actual = is_map_key_expression_cases()
        .into_iter()
        .map(|(key, map, _)| scenario.run_etf("is_map_key_result", vec![key, map]))
        .collect::<Vec<_>>();
    let compound = compound_non_integer();
    let nonmap = compound_non_map_term();
    actual.push(scenario.run_etf("is_map_key_result", vec![compound.clone(), nonmap.clone()]));
    actual.push(scenario.run_etf(
        "is_map_key_guard",
        vec![compound.clone(), is_map_key_compound_map()],
    ));
    actual.push(scenario.run_etf(
        "is_map_key_guard",
        vec![etf_integer(99), is_map_key_hamt_map()],
    ));
    actual.push(scenario.run_etf("is_map_key_guard", vec![compound, nonmap]));

    let expected = expected_is_map_key_rows();
    assert_eq!(etf_list(actual), expected);
    let Some(pinned) = run_is_map_key_pinned_otp() else {
        eprintln!("pinned OTP unavailable; is_map_key oracle excluded precisely");
        return;
    };
    assert_eq!(pinned, expected);
}

#[cfg(feature = "term-heap-kernel-migration")]
#[test]
fn selected_map_get_matches_pinned_otp_for_exact_values_badkey_badmap_and_guards() {
    let mut scenario = Scenario::new(FIXTURE);
    let mut actual = map_get_success_cases()
        .into_iter()
        .map(|(key, map, _)| scenario.run_etf("map_get_result", vec![key, map]))
        .collect::<Vec<_>>();
    actual.extend(
        map_get_missing_cases()
            .into_iter()
            .map(|(key, map)| scenario.run_etf("map_get_result", vec![key, map])),
    );
    let compound = compound_non_integer();
    let nonmap = compound_non_map_term();
    actual.push(scenario.run_etf("map_get_result", vec![compound.clone(), nonmap.clone()]));
    actual.push(scenario.run_etf(
        "map_get_guard",
        vec![
            compound.clone(),
            EtfTerm::Map(vec![(compound.clone(), map_get_compound_value())]),
            map_get_compound_value(),
        ],
    ));
    actual.push(scenario.run_etf(
        "map_get_guard",
        vec![etf_integer(99), is_map_key_hamt_map(), etf_atom("missing")],
    ));
    actual.push(scenario.run_etf("map_get_guard", vec![compound, nonmap, etf_atom("missing")]));

    let expected = expected_map_get_rows();
    assert_eq!(etf_list(actual), expected);
    let Some(pinned) = run_map_get_pinned_otp() else {
        eprintln!("pinned OTP unavailable; map_get oracle excluded precisely");
        return;
    };
    assert_eq!(pinned, expected);
}

#[cfg(feature = "term-heap-kernel-migration")]
#[test]
fn selected_early_service_finish_folds_base_reductions_once() {
    let mut scenario = Scenario::new(FIXTURE);
    let entry = scenario.spawn(
        "band_cost_run",
        vec![etf_integer(1), etf_integer(-1), etf_integer(1)],
    );
    let metrics = scenario.scheduler.vm_registries().runtime_metrics.clone();
    let before = metrics.reductions_total();

    let first = scenario.scheduler.run_one();
    assert!(
        matches!(first, RunResult::Waiting(ref pid) if pid == &entry),
        "the first lexical workspace boundary must park the selected process: {first:?}",
    );
    let vm_delta = metrics.reductions_total() - before;
    let process_delta = scenario
        .scheduler
        .test_with_resident(&entry, |process| process.reductions)
        .expect("the service-boundary process remains resident");
    assert_eq!(
        vm_delta, 1,
        "the early slot must fold its one base reduction"
    );
    assert_eq!(
        process_delta, vm_delta,
        "process and VM reduction totals must share the early-finish fold",
    );

    assert_eq!(
        scenario.drive_to_exit(&entry),
        vec![Token::Atom("ok".to_owned())]
    );
}

#[cfg(all(feature = "term-heap-kernel-migration", feature = "test-observability"))]
#[test]
fn selected_map_size_badmap_retries_with_one_root_and_no_provider_replay() {
    let mut scenario = Scenario::new(FIXTURE);
    assert_eq!(
        scenario.run("map_size_guard", vec![compound_non_map()]),
        vec![Token::Atom("not_map".to_owned())],
        "a guard failure follows its fail label without publishing badmap",
    );
    assert_eq!(
        dreamvm_bif_erlang::test_take_selected_map_size_invocations(),
        1,
        "the real guard invokes the lexical provider once",
    );
    assert_eq!(
        Scheduler::test_take_map_size_badmap_attempts(),
        0,
        "guard failure never reaches destination badmap materialization",
    );
    scenario
        .scheduler
        .test_force_next_map_size_badmap_prepublication_refusal();
    let entry = scenario.spawn("map_size_result", vec![compound_non_map()]);

    let mut attempts = 0usize;
    for _ in 0..DRIVE_BUDGET {
        match scenario.scheduler.run_one() {
            RunResult::Exited(pid, _, _) | RunResult::Exception(pid, _) if pid == entry => {
                panic!("map_size caller completed before the forced refusal was observed")
            }
            RunResult::NodeTerminated(_) | RunResult::HaltRequested(_) => {
                panic!("node terminated before the forced map_size refusal")
            }
            _ => {}
        }
        attempts += Scheduler::test_take_map_size_badmap_attempts();
        if attempts != 0 {
            break;
        }
    }
    assert_eq!(
        attempts, 1,
        "one fully prepared badmap terminal is refused before publication",
    );
    assert_eq!(
        dreamvm_bif_erlang::test_take_selected_map_size_invocations(),
        1,
        "the lexical provider runs exactly once before destination retry",
    );
    assert_eq!(
        scenario
            .scheduler
            .test_selected_map_size_badmap_observation(&entry),
        Some((1, true)),
        "the compound offender remains one inventoried argument root behind the retry marker",
    );

    assert_eq!(scenario.drive_to_exit(&entry), expected_map_size_badmap());
    attempts += Scheduler::test_take_map_size_badmap_attempts();
    assert_eq!(
        attempts, 2,
        "one retry commits the retained badmap terminal"
    );
    assert_eq!(
        dreamvm_bif_erlang::test_take_selected_map_size_invocations(),
        0,
        "destination retry does not reinvoke the lexical provider",
    );
    assert_eq!(
        scenario
            .scheduler
            .test_selected_map_size_badmap_observation(&entry),
        None,
        "terminal publication retires the marker and its sole argument root",
    );
}
