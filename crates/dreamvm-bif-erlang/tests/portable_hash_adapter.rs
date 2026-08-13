//! Compact coverage of DREAM's borrowed term-hash adapter.
//!
//! OTP full-word goldens live once in `erly-term-hash`. These tests encode
//! representative DREAM values to ETF, then require the DREAM and ETF
//! adapters to produce the same canonical result.

use std::str::FromStr;
use std::sync::Arc;

use dreamvm_term::{
    AtomIndex, FunClosure, FunKind, NativeRecord, Pid as DreamPid, Port as DreamPort,
    Ref as DreamRef, Term, portable_hash,
};
use erly_etf::{decode_with_prefix, portable_hash as etf_hash};
use erly_symbols::{Atom, Pid, Port, Ref};
use num_bigint::BigInt;

fn atom(name: &str) -> Atom {
    Atom::from_utf8(name.as_bytes()).expect("valid test atom")
}

fn indexed_atom(name: &str, index: u32) -> AtomIndex {
    AtomIndex::pack(atom(name), index, 0)
}

fn list(elements: impl IntoIterator<Item = Term>, tail: Term) -> Term {
    let mut elements: Vec<Term> = elements.into_iter().collect();
    let mut result = tail;
    while let Some(element) = elements.pop() {
        result = Term::cons(element, result);
    }
    result
}

fn external_fun() -> Term {
    Term::fun(FunClosure {
        module: indexed_atom("erlang", 10),
        function: indexed_atom("length", 11),
        arity: 1,
        fun_label: u32::MAX,
        env: Vec::new(),
        index: 0,
        old_index: 0,
        old_uniq: 0,
        new_uniq: None,
        kind: FunKind::External,
        creator: None,
    })
}

fn local_fun(old_index: i32) -> Term {
    let creator = DreamPid::external(Pid::new(atom("nonode@nohost"), 0, 0, 0));
    Term::fun(FunClosure {
        module: indexed_atom("adapter_fun", 12),
        function: indexed_atom("-f/0-fun-0-", 13),
        arity: 0,
        fun_label: 1,
        env: vec![Term::int(7), Term::atom(atom("captured"))],
        index: 2,
        old_index,
        old_uniq: 3,
        new_uniq: Some(Box::new([4; 16])),
        kind: FunKind::Local,
        creator: Some(creator),
    })
}

#[test]
fn local_fun_old_index_is_not_portable_hash_identity() {
    let low = local_fun(-17);
    let high = local_fun(42);
    assert_eq!(
        portable_hash::make_hash2(&low),
        portable_hash::make_hash2(&high)
    );
    assert_eq!(
        portable_hash::make_hash(&low),
        portable_hash::make_hash(&high)
    );
}

fn record(fields: Vec<(AtomIndex, Term)>) -> Term {
    Term::native_record(NativeRecord {
        module: indexed_atom("adapter_record", 20),
        name: indexed_atom("sample", 21),
        is_exported: true,
        fields,
    })
}

#[track_caller]
fn assert_adapter_equivalence(label: &str, term: &Term) {
    let bytes = dreamvm_etf::term_to_binary(term).expect("matrix term is ETF-serializable");
    let etf = decode_with_prefix(&bytes).expect("DREAM ETF decodes in canonical erly adapter");
    assert_eq!(
        portable_hash::make_hash2(term),
        etf_hash::make_hash2(&etf),
        "{label}: make_hash2 adapter mismatch"
    );
    assert_eq!(
        portable_hash::make_hash(term),
        etf_hash::make_hash(&etf),
        "{label}: legacy make_hash adapter mismatch"
    );
}

#[test]
fn every_portable_dream_representation_matches_the_canonical_etf_adapter() {
    let node = atom("adapter@localhost");
    let proper_bytes = list(
        [Term::int(1), Term::int(2), Term::int(3), Term::int(4)],
        Term::nil(),
    );
    let improper = list([Term::int(1), Term::atom(atom("middle"))], Term::int(9));
    let flat_map = Term::map_from_pairs(vec![
        (Term::atom(atom("a")), Term::int(1)),
        (Term::atom(atom("b")), Term::int(2)),
    ]);
    let hamt_map = Term::map_from_pairs(
        (0..40)
            .map(|value| (Term::int(value), Term::int(value * 2)))
            .collect(),
    );
    let pid = Term::pid(DreamPid::external(Pid::new(node.clone(), 7, 3, 2)));
    let port = Term::port(DreamPort::external(Port::new(
        node.clone(),
        (1u64 << 40) + 9,
        2,
    )));
    let reference = Term::reference(DreamRef::external(
        Ref::new(node, 2, &[17, 18, 19]).expect("valid reference"),
    ));

    let matrix = vec![
        ("small integer", Term::int(42)),
        ("last OTP small", Term::int((1i64 << 59) - 1)),
        ("first OTP big", Term::int(1i64 << 59)),
        (
            "owned bigint",
            Term::bigint(BigInt::from_str("1208925819614629174706176").unwrap()),
        ),
        ("float", Term::float(2.5)),
        ("negative zero", Term::float(-0.0)),
        ("atom", Term::atom(atom("hello"))),
        ("nil", Term::nil()),
        ("proper byte list", proper_bytes),
        ("improper mixed list", improper),
        (
            "tuple",
            Term::tuple(vec![Term::int(1), Term::atom(atom("two"))]),
        ),
        ("flat map", flat_map),
        ("HAMT map", hamt_map),
        ("binary", Term::binary(vec![0, 1, 2, 255])),
        (
            "sub-byte bitstring",
            Term::bitstring(Arc::from([0b1010_0000u8]), 0, 3),
        ),
        ("pid", pid),
        ("port", port),
        ("reference", reference),
        ("external fun", external_fun()),
        ("local fun with environment", local_fun(-17)),
        ("empty native record", record(Vec::new())),
        (
            "single-field native record",
            record(vec![(indexed_atom("only", 22), Term::int(8))]),
        ),
    ];

    for (label, term) in matrix {
        assert_adapter_equivalence(label, &term);
    }
}
