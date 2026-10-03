//! Selected portable hash calls agree with the canonical ETF hash adapter.

use dreamvm_test_harness::Harness;
use erly_etf::{Term, portable_hash};
use erly_symbols::{Atom, Pid, Port, Ref};

fn atom(name: &str) -> Atom {
    Atom::from_utf8(name.as_bytes()).expect("valid test atom")
}

fn harness() -> Harness {
    let mut harness = Harness::new();
    harness
        .load_fixture("fun_call_test")
        .expect("load apply wrapper");
    harness
}

fn hash(harness: &Harness, function: &str, value: &Term) -> Term {
    let result = harness.call(
        "fun_call_test",
        "apply_local",
        &[
            Term::Export(erly_etf::Export {
                module: atom("erlang"),
                function: atom(function),
                arity: 2,
            }),
            Term::List {
                elements: vec![value.clone(), Term::SmallInteger(97)],
                tail: Box::new(Term::Nil),
            },
        ],
    );
    dreamvm_etf::owned_to_etf(result.expect_ok()).expect("project selected hash")
}

fn local_fun(old_index: i32) -> Term {
    Term::new_fun(erly_etf::NewFun {
        size: 0,
        module: atom("adapter_fun"),
        arity: 0,
        uniq: [4; 16],
        index: 2,
        old_index,
        old_uniq: 3,
        pid: Pid::new(atom("nonode@nohost"), 0, 0, 0),
        free_vars: vec![Term::SmallInteger(7), Term::Atom(atom("captured"))],
    })
}

#[test]
fn local_fun_old_index_is_not_portable_hash_identity() {
    let harness = harness();
    for function in ["phash2", "phash"] {
        assert_eq!(
            hash(&harness, function, &local_fun(-17)),
            hash(&harness, function, &local_fun(42)),
        );
    }
}

#[test]
fn admitted_portable_representations_match_the_canonical_etf_adapter() {
    let harness = harness();
    let node = atom("adapter@localhost");
    let big = |digits| {
        Term::BigInt(erly_etf::BigInt {
            sign: erly_etf::Sign::Positive,
            digits,
        })
    };
    let matrix = vec![
        ("small integer", Term::SmallInteger(42)),
        (
            "last OTP small",
            big(((1u64 << 59) - 1).to_le_bytes().to_vec()),
        ),
        ("first OTP big", big((1u64 << 59).to_le_bytes().to_vec())),
        ("large bigint", big(vec![0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1])),
        ("float", Term::Float(2.5.try_into().expect("finite float"))),
        (
            "negative zero",
            Term::Float((-0.0).try_into().expect("finite negative zero")),
        ),
        ("atom", Term::Atom(atom("hello"))),
        ("nil", Term::Nil),
        (
            "proper byte list",
            Term::List {
                elements: (1..=4).map(Term::SmallInteger).collect(),
                tail: Box::new(Term::Nil),
            },
        ),
        (
            "improper mixed list",
            Term::List {
                elements: vec![Term::SmallInteger(1), Term::Atom(atom("middle"))],
                tail: Box::new(Term::SmallInteger(9)),
            },
        ),
        (
            "tuple",
            Term::Tuple(vec![Term::SmallInteger(1), Term::Atom(atom("two"))]),
        ),
        (
            "flat map",
            Term::Map(vec![
                (Term::Atom(atom("a")), Term::SmallInteger(1)),
                (Term::Atom(atom("b")), Term::SmallInteger(2)),
            ]),
        ),
        (
            "HAMT map",
            Term::Map(
                (0..40)
                    .map(|n| (Term::Integer(n), Term::Integer(n * 2)))
                    .collect(),
            ),
        ),
        ("binary", Term::Binary(vec![0, 1, 2, 255])),
        (
            "sub-byte bitstring",
            Term::BitBinary(erly_etf::BitBinary::new(vec![0b1010_0000], 3).expect("valid bits")),
        ),
        ("pid", Term::Pid(Pid::new(node.clone(), 7, 3, 2))),
        (
            "port",
            Term::Port(Port::new(node.clone(), (1u64 << 40) + 9, 2)),
        ),
        (
            "reference",
            Term::Reference(Ref::new(node, 2, &[17, 18, 19]).expect("valid reference")),
        ),
        (
            "external fun",
            Term::Export(erly_etf::Export {
                module: atom("erlang"),
                function: atom("length"),
                arity: 1,
            }),
        ),
        ("local fun with environment", local_fun(-17)),
    ];
    for (label, value) in matrix {
        for (function, expected) in [
            (
                "phash2",
                u64::from(
                    portable_hash::phash2_range(&value, 97)
                        .expect("portable hash2")
                        .expect("valid range"),
                ),
            ),
            (
                "phash",
                portable_hash::phash_range(&value, 97)
                    .expect("portable legacy hash")
                    .expect("valid range"),
            ),
        ] {
            assert_eq!(
                hash(&harness, function, &value),
                Term::SmallInteger(u8::try_from(expected).expect("range 97")),
                "{label}: {function}"
            );
        }
    }
}
