//! Differential corpus for OTP's `make_hash2` and legacy `make_hash`.
//!
//! Full words were captured from the `mise.toml`-pinned OTP 29 runtime with
//! `erlang:phash2(T, 1 bsl 32)` and `erlang:phash(T, 1 bsl 32)`. The latter
//! returns `make_hash(T) + 1`.

#![allow(clippy::approx_constant)]

use std::str::FromStr;

use erly_etf::{
    BigInt, BitBinary, EtfFloat, Export, NativeRecord, NewFun, Sign, Term, decode_with_prefix,
    portable_hash,
};
use erly_symbols::{Atom, Pid, Port, Ref};
use num_bigint::BigInt as NumBigInt;

fn integer(value: i64) -> Term {
    if let Ok(value) = u8::try_from(value) {
        Term::SmallInteger(value)
    } else if let Ok(value) = i32::try_from(value) {
        Term::Integer(value)
    } else {
        let value = NumBigInt::from(value);
        let (sign, digits) = value.to_bytes_le();
        Term::BigInt(BigInt {
            sign: if sign == num_bigint::Sign::Minus {
                Sign::Negative
            } else {
                Sign::Positive
            },
            digits,
        })
    }
}

fn big_integer(value: &str) -> Term {
    let value = NumBigInt::from_str(value).expect("valid bignum fixture");
    let (sign, digits) = value.to_bytes_le();
    Term::BigInt(BigInt {
        sign: if sign == num_bigint::Sign::Minus {
            Sign::Negative
        } else {
            Sign::Positive
        },
        digits,
    })
}

fn float(value: f64) -> Term {
    Term::Float(EtfFloat::try_from(value).expect("finite float fixture"))
}

fn atom(name: &str) -> Term {
    Term::Atom(Atom::from_utf8(name.as_bytes()).expect("valid atom fixture"))
}

fn tuple(elements: Vec<Term>) -> Term {
    Term::Tuple(elements)
}

fn list(elements: Vec<Term>) -> Term {
    Term::List {
        elements,
        tail: Box::new(Term::Nil),
    }
}

fn improper_list(elements: Vec<Term>, tail: Term) -> Term {
    Term::List {
        elements,
        tail: Box::new(tail),
    }
}

fn charlist(value: &str) -> Term {
    list(value.bytes().map(Term::SmallInteger).collect())
}

fn map(pairs: Vec<(Term, Term)>) -> Term {
    Term::Map(pairs)
}

#[track_caller]
fn assert_hash2(term: &Term, full: u32) {
    let outcome = portable_hash::make_hash2(term).expect("hash2 term is supported");
    assert_eq!(outcome.hash, full, "full make_hash2 differs from OTP 29");
    assert_eq!(
        portable_hash::phash2(term).unwrap(),
        full & ((1 << 27) - 1),
        "phash2/1 mask differs"
    );
    assert_eq!(
        portable_hash::phash2_range(term, 1u64 << 32).unwrap(),
        Some(full),
        "phash2/2 full-range special case differs"
    );
}

#[track_caller]
fn assert_legacy(term: &Term, full_one_based: u64) {
    let hash = portable_hash::make_hash(term).expect("legacy hash term is supported");
    assert_eq!(
        u64::from(hash) + 1,
        full_one_based,
        "full make_hash + 1 differs from OTP 29"
    );
    for range in [1u64, 3, 17, 256, 1000, 65_535, 1u64 << 32] {
        assert_eq!(
            portable_hash::phash_range(term, range).unwrap(),
            Some(1 + u64::from(hash) % range),
            "legacy range reduction differs for range {range}"
        );
    }
}

#[test]
fn integer_boundaries_match_otp() {
    let cases = [
        (integer(0), 3_175_731_469, 1),
        (integer(1), 539_485_162, 2_788_898_428),
        (integer(-1), 1_117_813_597, 1_680_185_270),
        (integer(42), 701_417_368, 1_169_616_943),
        (integer(1 << 27), 2_562_491_755, 2_147_483_673),
        (integer(1 << 31), 2_832_818_325, 385),
        (
            big_integer("576460752303423487"),
            1_638_133_000,
            3_114_282_913,
        ),
        (
            big_integer("-576460752303423488"),
            2_316_875_190,
            2_147_489_129,
        ),
        (
            big_integer("576460752303423488"),
            2_442_888_721,
            2_147_483_673,
        ),
        (big_integer("9223372036854775808"), 710_941_318, 385),
        (
            big_integer("18446744073709551616"),
            2_519_041_713,
            2_788_898_428,
        ),
        (
            big_integer("123456789012345678901234567890"),
            3_353_369_072,
            2_723_083_119,
        ),
        (
            big_integer("-123456789012345678901234567890"),
            1_643_812_671,
            1_505_784_947,
        ),
    ];
    for (term, hash2, legacy) in &cases {
        assert_hash2(term, *hash2);
        assert_legacy(term, *legacy);
    }
}

#[test]
fn noncanonical_bigint_storage_hashes_by_value() {
    let one = Term::BigInt(BigInt {
        sign: Sign::Positive,
        digits: vec![1, 0, 0],
    });
    let negative_zero = Term::BigInt(BigInt {
        sign: Sign::Negative,
        digits: vec![0, 0],
    });
    assert_eq!(
        portable_hash::make_hash2(&one).unwrap().hash,
        portable_hash::make_hash2(&integer(1)).unwrap().hash
    );
    assert_eq!(
        portable_hash::make_hash2(&negative_zero).unwrap().hash,
        portable_hash::make_hash2(&integer(0)).unwrap().hash
    );
    assert_eq!(
        portable_hash::make_hash(&negative_zero).unwrap(),
        portable_hash::make_hash(&integer(0)).unwrap()
    );
}

#[test]
fn floats_atoms_and_nil_match_otp() {
    let cases = [
        (float(0.0), 423_528_920, 1),
        (float(-0.0), 423_528_920, 1),
        (float(1.5), 2_023_646_235, 1_073_217_537),
        (float(3.14), 3_731_709_215, 300_063_656),
        (atom("ok"), 1_883, 1_884),
        (atom("undefined"), 180_132_084, 180_132_085),
        (atom("café"), 432_201, 432_202),
        (atom(""), 0, 1),
        (Term::Nil, 3_468_870_702, 2),
    ];
    for (term, hash2, legacy) in &cases {
        assert_hash2(term, *hash2);
        assert_legacy(term, *legacy);
    }
}

#[test]
fn lists_and_tuples_match_otp() {
    let cases = [
        (
            list(vec![integer(1), integer(2), integer(3)]),
            4_186_538_188,
            3_336_869_158,
        ),
        (charlist("abc"), 519_996_486, 3_654_580_166),
        (
            improper_list(vec![integer(1), integer(2)], integer(3)),
            4_169_601_349,
            265_598_415,
        ),
        (tuple(vec![]), 221_703_996, 1),
        (
            tuple(vec![integer(1), integer(2), integer(3)]),
            2_847_307_263,
            4_267_354_534,
        ),
        (
            tuple(vec![
                atom("ok"),
                list(vec![integer(1), tuple(vec![integer(2), integer(3)])]),
                charlist("tail"),
            ]),
            4_025_553_653,
            2_588_920_109,
        ),
    ];
    for (term, hash2, legacy) in &cases {
        assert_hash2(term, *hash2);
        assert_legacy(term, *legacy);
    }

    let large_tuple = tuple((1..=300).map(integer).collect());
    assert_hash2(&large_tuple, 770_782_224);
}

#[test]
fn maps_are_pair_order_independent_and_match_otp() {
    let forward = map(vec![
        (atom("a"), integer(1)),
        (atom("b"), integer(2)),
        (atom("c"), integer(3)),
    ]);
    let reverse = map(vec![
        (atom("c"), integer(3)),
        (atom("b"), integer(2)),
        (atom("a"), integer(1)),
    ]);
    for term in [&forward, &reverse] {
        assert_hash2(term, 2_917_215_955);
        assert_legacy(term, 3_185_656_567);
    }

    let nested = map(vec![(
        atom("outer"),
        map(vec![(atom("inner"), integer(1))]),
    )]);
    assert_hash2(&nested, 1_759_547_092);
}

#[test]
fn binaries_and_bitstrings_match_otp() {
    let binary_cases = [
        (Term::Binary(vec![]), 147_926_629, 1),
        (Term::Binary(b"abc".to_vec()), 1_306_188_027, 1_972_007_566),
        (
            Term::Binary((1u8..=12).collect()),
            1_714_375_065,
            792_277_795,
        ),
        (
            Term::Binary((1u8..=13).collect()),
            92_101_820,
            2_025_222_233,
        ),
    ];
    for (term, hash2, legacy) in &binary_cases {
        assert_hash2(term, *hash2);
        assert_legacy(term, *legacy);
    }

    let bits_5_3 = Term::BitBinary(BitBinary::new(vec![0b1010_0000], 3).unwrap());
    assert_hash2(&bits_5_3, 3_354_768_668);
    assert_legacy(&bits_5_3, 3_507_216_109);

    let bits_255_15_4 = Term::BitBinary(BitBinary::new(vec![255, 0b1111_0000], 4).unwrap());
    assert_hash2(&bits_255_15_4, 1_063_457_554);
    assert_legacy(&bits_255_15_4, 3_393_062_882);
}

fn decode_hex(hex: &str) -> Term {
    fn nibble(byte: u8) -> u8 {
        match byte {
            b'0'..=b'9' => byte - b'0',
            b'A'..=b'F' => byte - b'A' + 10,
            b'a'..=b'f' => byte - b'a' + 10,
            _ => panic!("invalid hex fixture"),
        }
    }
    let bytes = hex.as_bytes();
    assert_eq!(bytes.len() % 2, 0);
    let decoded: Vec<u8> = bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|pair| (nibble(pair[0]) << 4) | nibble(pair[1]))
        .collect();
    decode_with_prefix(&decoded).expect("OTP ETF fixture decodes")
}

#[test]
fn identities_match_otp() {
    let cases = [
        (
            "8358770D6E6F6E6F6465406E6F686F73740000002A0000000700000000",
            4_127_019_840,
            2_887_412_555,
        ),
        (
            "8378770D6E6F6E6F6465406E6F686F7374000000000000000000000000",
            2_167_609_773,
            1,
        ),
        (
            "835A0003770D6E6F6E6F6465406E6F686F737400000000000132ECCD90000718F59499",
            4_091_832_903,
            975_350_448,
        ),
    ];
    for (etf, hash2, legacy) in cases {
        let term = decode_hex(etf);
        assert_hash2(&term, hash2);
        assert_legacy(&term, legacy);
    }

    let node = Atom::known("nonode@nohost");
    let serial_zero = Term::Pid(Pid::new(node.clone(), 42, 0, 0));
    let serial_seven = Term::Pid(Pid::new(node.clone(), 42, 7, 0));
    assert_eq!(
        portable_hash::make_hash2(&serial_zero).unwrap().hash,
        portable_hash::make_hash2(&serial_seven).unwrap().hash
    );
    let ref_tail = Term::Reference(Ref::new(node.clone(), 0, &[1, 2, 3]).unwrap());
    let ref_other_tail = Term::Reference(Ref::new(node.clone(), 0, &[1, 9, 8]).unwrap());
    assert_eq!(
        portable_hash::make_hash2(&ref_tail).unwrap().hash,
        portable_hash::make_hash2(&ref_other_tail).unwrap().hash
    );
    let high_port = Term::Port(Port::new(node, (1u64 << 40) | 7, 0));
    assert!(portable_hash::make_hash2(&high_port).is_ok());
    assert!(portable_hash::make_hash(&high_port).is_ok());
}

#[test]
fn external_and_local_funs_match_otp() {
    let external = Term::Export(Export {
        module: Atom::known("lists"),
        function: Atom::known("reverse"),
        arity: 1,
    });
    assert_hash2(&external, 805_116_612);
    assert_legacy(&external, 3_713_832_296);

    // Captured from OTP 29 for `Y = 42, fun(X) -> X + Y end`. The shell
    // closure carries erl_eval's environment, which usefully exercises a
    // complex free-variable graph rather than an empty synthetic fun.
    let closure = decode_hex(
        "8370000000BA01F8252FF67BF4D3067E8A9A41CD3DCF260000002A00000001770865726C5F6576616C612A6207C1297F58770D6E6F6E6F6465406E6F686F7374000000000000000000000000680661016C000000016802770159612A6A77046E6F6E6577046E6F6E6574000000006C0000000168057706636C6175736561016C000000016803770376617261017701586A6A6C00000001680577026F70610177012B6803770376617261017701586803770376617261017701596A6A",
    );
    assert!(matches!(closure, Term::NewFun(_)));
    assert_hash2(&closure, 1_270_197_171);
    assert_legacy(&closure, 3_846_147_483);
}

fn native_record(module: &str, name: &str, exported: bool, fields: Vec<(&str, Term)>) -> Term {
    Term::native_record(NativeRecord {
        module: Atom::known(module),
        name: Atom::known(name),
        is_exported: exported,
        fields: fields
            .into_iter()
            .map(|(field, value)| (Atom::known(field), value))
            .collect(),
    })
}

#[test]
fn native_record_portable_boundary_is_explicit() {
    let empty = native_record("phrec", "empty", false, vec![]);
    assert_hash2(&empty, 1_736_119_711);
    assert_eq!(
        portable_hash::make_hash(&empty),
        Err(portable_hash::HashError::LegacyNativeRecord)
    );

    let one = native_record("phrec", "one", true, vec![("only", integer(42))]);
    assert_hash2(&one, 1_285_626_107);

    let multiple = native_record(
        "phrec",
        "scr",
        false,
        vec![("z", integer(1)), ("a", integer(2)), ("m", integer(3))],
    );
    assert_eq!(
        portable_hash::make_hash2(&multiple),
        Err(portable_hash::HashError::NonPortableNativeRecordOrder { field_count: 3 })
    );
}

#[test]
fn range_validation_is_typed_and_non_panicking() {
    let term = tuple(vec![integer(1), integer(2), integer(3)]);
    assert_eq!(portable_hash::phash2_range(&term, 0).unwrap(), None);
    assert_eq!(
        portable_hash::phash2_range(&term, (1u64 << 32) + 1).unwrap(),
        None
    );
    assert_eq!(portable_hash::phash_range(&term, 0).unwrap(), None);
    assert_eq!(
        portable_hash::phash_range(&term, (1u64 << 32) + 1).unwrap(),
        None
    );
}

#[test]
fn iterations_follow_otp_make_hash2_trap_points() {
    // erl_term_hashing.c `make_hash2`: one for each term after the root, each
    // stacked element beyond a tuple's first, each map pair stacked and each
    // pair and map end unstacked, each 12 bytes of a binary (at least one),
    // and each further cell of a byte string.
    let iterations = |term: &Term| portable_hash::make_hash2(term).unwrap().iterations;
    assert_eq!(iterations(&integer(7)), 0);
    assert_eq!(iterations(&atom("ok")), 0);
    assert_eq!(
        iterations(&tuple(vec![atom("a"), atom("b"), atom("c")])),
        2 + 3
    );
    // [1000, 2000]: each head, the second cell, and the final nil.
    assert_eq!(iterations(&list(vec![integer(1000), integer(2000)])), 4);
    // "abc": two further cells and the final nil.
    assert_eq!(iterations(&charlist("abc")), 3);
    let two_pairs = map(vec![(atom("a"), integer(1)), (atom("b"), integer(2))]);
    assert_eq!(iterations(&two_pairs), 2 + 4 + 2 + 1);
    assert_eq!(iterations(&Term::Binary(vec![])), 0);
    assert_eq!(iterations(&Term::Binary(vec![0; 11])), 1);
    assert_eq!(iterations(&Term::Binary(vec![0; 25])), 2);
    assert_eq!(
        iterations(&big_integer("340282366920938463463374607431768211456")),
        3
    );
}

#[test]
fn one_hundred_thousand_list_cells_are_iterative() {
    let term = list(std::iter::repeat_n(Term::SmallInteger(97), 100_000).collect());
    let outcome = portable_hash::make_hash2(&term).expect("deep list hashes");
    // OTP's `make_hash2` counts each further cell of a byte string and the
    // final nil, not the root.
    assert_eq!(outcome.iterations, 100_000);
    assert!(portable_hash::make_hash(&term).is_ok());
}

#[test]
fn one_hundred_thousand_nested_tuples_are_iterative() {
    let mut term = Term::SmallInteger(0);
    for _ in 0..100_000 {
        term = Term::Tuple(vec![term]);
    }
    let outcome = portable_hash::make_hash2(&term).expect("deep tuple hashes");
    // Each one-element tuple stacks nothing beyond its element, which is
    // one iteration; the root is not counted.
    assert_eq!(outcome.iterations, 100_000);
    assert!(portable_hash::make_hash(&term).is_ok());
}

#[test]
fn every_etf_variant_reaches_an_explicit_hash_result() {
    let node = Atom::known("nonode@nohost");
    let variants = vec![
        Term::SmallInteger(1),
        Term::Integer(-1),
        big_integer("18446744073709551616"),
        float(1.25),
        atom("ok"),
        tuple(vec![integer(1)]),
        Term::Nil,
        list(vec![integer(1)]),
        Term::Binary(vec![1]),
        Term::BitBinary(BitBinary::new(vec![0x80], 1).unwrap()),
        map(vec![(atom("a"), integer(1))]),
        native_record("m", "r", false, vec![]),
        Term::Pid(Pid::new(node.clone(), 1, 2, 0)),
        Term::Port(Port::new(node.clone(), 1, 0)),
        Term::Reference(Ref::new(node.clone(), 0, &[1]).unwrap()),
        Term::Export(Export {
            module: Atom::known("lists"),
            function: Atom::known("reverse"),
            arity: 1,
        }),
        Term::new_fun(NewFun {
            size: 0,
            arity: 1,
            uniq: [0; 16],
            index: 2,
            module: Atom::known("m"),
            old_index: 2,
            old_uniq: 3,
            pid: Pid::new(node, 1, 0, 0),
            free_vars: vec![integer(4)],
        }),
    ];
    for term in variants {
        assert!(
            portable_hash::make_hash2(&term).is_ok(),
            "variant has an explicit hash2 path: {term:?}"
        );
    }
}
