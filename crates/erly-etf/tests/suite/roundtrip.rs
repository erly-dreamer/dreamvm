// Round-trip property tests: arbitrary Term -> encode -> decode == original.
//
// Each variant has a bounded proptest generator. The composed recursive
// generator is depth-limited so proptest does not build unboundedly deep
// trees and so test runtime stays in CI-acceptable bounds.
//
// All Term variants are included in the generator. Pid, Port, and Reference
// are generated with creation in 0..=100 (covering the creation=0 case per
// ADR 0012) and are present in the leaf set at weight 1 each alongside the
// other leaf variants. NewFun is included at depth > 0.

use erly_etf::{
    BigInt, BitBinary, EtfFloat, Export, NativeRecord, NewFun, Sign, Term, compare_terms_exact,
    decode_with_prefix, encode_with_prefix, terms_identical,
};
use erly_symbols::{Atom, Pid, Port, Ref};
use proptest::prelude::*;

// ---------------------------------------------------------------------------
// Atom strategy
// ---------------------------------------------------------------------------

fn arb_atom() -> impl Strategy<Value = Atom> {
    // Generate valid atom names: non-empty strings up to 32 chars from a
    // limited charset to keep things fast. The OTP cap is 255 codepoints;
    // we stay well below to avoid hitting the cap while still exercising
    // the interesting range.
    proptest::string::string_regex("[a-z_@][a-z0-9_@]{0,30}")
        .expect("valid regex")
        .prop_map(|s| s.parse::<Atom>().expect("atom"))
}

fn arb_atom_any_len() -> impl Strategy<Value = Atom> {
    // Covers the short (SMALL_ATOM_UTF8_EXT) path only. UTF-8 byte length
    // <= 255 uses the short tag. We do not need > 255 bytes here since atom
    // names are capped at 255 chars and ASCII chars are 1 byte each, so
    // ATOM_UTF8_EXT fires only for > 255-byte atoms, which are impossible
    // with OTP's 255-codepoint cap on ASCII content.
    // We still test the boundary via atoms exactly 255 chars long.
    prop_oneof![
        arb_atom(),
        // 255 ascii chars: exercises the SMALL_ATOM_UTF8_EXT max-size path.
        Just("a".repeat(255).parse::<Atom>().expect("255-char atom"))
    ]
}

// ---------------------------------------------------------------------------
// Leaf term strategies (non-recursive)
// ---------------------------------------------------------------------------

fn arb_small_integer() -> impl Strategy<Value = Term> {
    any::<u8>().prop_map(Term::SmallInteger)
}

fn arb_integer() -> impl Strategy<Value = Term> {
    // INTEGER_EXT covers the full i32 range. Values 0..=255 encode as
    // INTEGER_EXT (not SMALL_INTEGER_EXT) because Term::Integer always
    // uses tag 98. Include the 0..=255 range so the strategy exercises
    // the full domain, not just the part outside the SmallInteger range.
    prop_oneof![any::<i32>().prop_map(Term::Integer),]
}

fn arb_bigint() -> impl Strategy<Value = Term> {
    // Allow 0 digits (the value 0) as well as up to 32 digits.
    (any::<bool>(), prop::collection::vec(any::<u8>(), 0..=32)).prop_map(|(neg, digits)| {
        Term::BigInt(BigInt {
            sign: if neg { Sign::Negative } else { Sign::Positive },
            digits,
        })
    })
}

fn arb_float() -> impl Strategy<Value = Term> {
    // Use finite floats only: EtfFloat::try_from rejects NaN/Inf,
    // and the decoder also rejects them.
    prop_oneof![
        Just(Term::Float(EtfFloat::try_from(0.0_f64).unwrap())),
        Just(Term::Float(EtfFloat::try_from(-0.0_f64).unwrap())),
        // Generate floats from random bit patterns kept finite (exponent
        // != all-1s avoids NaN/Inf) while covering both signs and every
        // finite exponent field, subnormals included.
        any::<u64>().prop_map(|bits| {
            let exponent = ((bits >> 52) & 0x7ff).min(0x7fe);
            let bits = (bits & 0x800f_ffff_ffff_ffff) | (exponent << 52);
            Term::Float(EtfFloat::try_from(f64::from_bits(bits)).unwrap())
        }),
    ]
}

fn arb_atom_term() -> impl Strategy<Value = Term> {
    arb_atom_any_len().prop_map(Term::Atom)
}

fn arb_nil() -> impl Strategy<Value = Term> {
    Just(Term::Nil)
}

fn arb_binary() -> impl Strategy<Value = Term> {
    prop::collection::vec(any::<u8>(), 0..=256).prop_map(Term::Binary)
}

fn arb_bit_binary() -> impl Strategy<Value = Term> {
    (prop::collection::vec(any::<u8>(), 1..=64), 1u8..=8u8).prop_map(|(bytes, bits)| {
        Term::BitBinary(BitBinary::new(bytes, bits).expect("valid bit count"))
    })
}

// ---------------------------------------------------------------------------
// Pid / Port / Ref strategies (valid construction only)
// ---------------------------------------------------------------------------

// Creation ranges include 0 per ADR 0012: OTP emits creation=0
// for local-encoding fast paths, so the encoder/decoder must
// round-trip cleanly through it.
fn arb_pid() -> impl Strategy<Value = Term> {
    (arb_atom(), 0u32..=0xFFFF, 0u32..=0xFFFF, 0u32..=100).prop_map(
        |(node, id, serial, creation)| {
            let pid = Pid::new(node, id, serial, creation);
            Term::Pid(pid)
        },
    )
}

fn arb_port() -> impl Strategy<Value = Term> {
    (arb_atom(), 0u64..=0xFFFF_FFFF, 0u32..=100).prop_map(|(node, id, creation)| {
        let port = Port::new(node, id, creation);
        Term::Port(port)
    })
}

fn arb_reference() -> impl Strategy<Value = Term> {
    (
        arb_atom(),
        0u32..=100,
        prop::collection::vec(any::<u32>(), 1usize..=3usize),
    )
        .prop_map(|(node, creation, ids)| {
            let r = Ref::new(node, creation, &ids).expect("valid ref");
            Term::Reference(r)
        })
}

fn arb_export() -> impl Strategy<Value = Term> {
    (arb_atom(), arb_atom(), any::<u8>()).prop_map(|(module, function, arity)| {
        Term::Export(Export {
            module,
            function,
            arity,
        })
    })
}

// ---------------------------------------------------------------------------
// Recursive compound term strategy (depth-limited)
// ---------------------------------------------------------------------------

/// Build a recursive [`Term`] strategy with a depth cap.
///
/// `depth=0` returns only leaf terms. Each compound generator (tuple, list,
/// map, NewFun free_vars) calls into `depth-1` to ensure termination.
fn arb_term(depth: u32) -> BoxedStrategy<Term> {
    let leaf = prop_oneof![
        arb_small_integer(),
        arb_integer(),
        arb_bigint(),
        arb_float(),
        arb_atom_term(),
        arb_nil(),
        arb_binary(),
        arb_bit_binary(),
        arb_pid(),
        arb_port(),
        arb_reference(),
        arb_export(),
    ];

    if depth == 0 {
        return leaf.boxed();
    }

    let child_depth = depth - 1;

    let tuple_strat = prop::collection::vec(arb_term(child_depth), 0..=8usize)
        .prop_map(Term::Tuple)
        .boxed();

    // Proper list (all SmallInteger for STRING_EXT path). At least 1 element
    // so the encoder does not normalize to Nil.
    let string_list = prop::collection::vec(any::<u8>(), 1..=64usize)
        .prop_map(|bytes| Term::List {
            elements: bytes.into_iter().map(Term::SmallInteger).collect(),
            tail: Box::new(Term::Nil),
        })
        .boxed();

    // Proper list with arbitrary element types (at least 1 element so the
    // encoder does not normalize to Nil).
    let proper_list = prop::collection::vec(arb_term(child_depth), 1..=6usize)
        .prop_map(|elems| Term::List {
            elements: elems,
            tail: Box::new(Term::Nil),
        })
        .boxed();

    // Improper list: [elem | non_nil_term]. The tail must not be a list
    // either: a decoded list's tail is never a `Term::List` (a chained or
    // flat list tail decodes as elements of the one list), so a nested
    // tail would not survive the round trip as written.
    let improper_list = (
        prop::collection::vec(arb_term(child_depth), 1..=4usize),
        arb_term(child_depth),
    )
        .prop_filter("improper tail must not be Nil or a list", |(_, tail)| {
            !matches!(tail, Term::Nil | Term::List { .. })
        })
        .prop_map(|(elems, tail)| Term::List {
            elements: elems,
            tail: Box::new(tail),
        })
        .boxed();

    // Map.
    let map_strat =
        prop::collection::vec((arb_term(child_depth), arb_term(child_depth)), 0..=4usize)
            .prop_filter("map keys must be unique", |pairs| {
                // OTP map keys identify by term identity, not tag: value-equal
                // integers across `SmallInteger`/`Integer`/`BigInt` spellings
                // are one key, and flatmaps also reject exact-order-equal keys
                // (the decoder pins `DuplicateMapKey` for both).
                pairs.iter().enumerate().all(|(index, (key, _))| {
                    pairs[index + 1..].iter().all(|(other_key, _)| {
                        !(terms_identical(key, other_key)
                            || compare_terms_exact(key, other_key).is_eq())
                    })
                })
            })
            .prop_map(Term::Map)
            .boxed();

    let native_record_strat = (
        arb_atom(),
        arb_atom(),
        any::<bool>(),
        prop::collection::vec((arb_atom(), arb_term(child_depth)), 0..=4usize),
    )
        .prop_map(|(module, name, is_exported, fields)| {
            Term::native_record(NativeRecord {
                module,
                name,
                is_exported,
                fields,
            })
        })
        .boxed();

    // NewFun with up to 2 free vars (keeping size small).
    let new_fun_strat = (
        arb_pid(),
        arb_atom(),
        any::<u8>(),
        any::<[u8; 16]>(),
        any::<u32>(),
        prop::collection::vec(arb_term(child_depth), 0..=2usize),
    )
        .prop_map(|(pid_term, module, arity, uniq, index, free_vars)| {
            let pid = match &pid_term {
                Term::Pid(p) => p.clone(),
                _ => unreachable!(),
            };
            Term::new_fun(NewFun {
                size: 0, // will be computed during encoding; decoder reads the wire value
                arity,
                uniq,
                index,
                module,
                old_index: 0,
                old_uniq: 0,
                pid,
                free_vars,
            })
        })
        .boxed();

    prop_oneof![
        // Weight leaf terms heavier to keep average depth low.
        3 => leaf,
        1 => tuple_strat,
        1 => string_list,
        1 => proper_list,
        1 => improper_list,
        1 => map_strat,
        1 => native_record_strat,
        1 => new_fun_strat,
    ]
    .boxed()
}

// ---------------------------------------------------------------------------
// Round-trip invariant
// ---------------------------------------------------------------------------

/// Encode, then decode, assert equal -- but for NewFun we compare
/// structural fields other than `size` (which gets computed/overwritten
/// during encode, so the decoded value will differ from an input where
/// `size = 0`).
fn assert_roundtrip(original: &Term) {
    let encoded = encode_with_prefix(original);
    let decoded = decode_with_prefix(&encoded)
        .unwrap_or_else(|e| panic!("decode failed for {:?}: {e}", original));
    assert_terms_equal(original, &decoded);
}

fn assert_terms_equal(expected: &Term, actual: &Term) {
    match (expected, actual) {
        (Term::NewFun(e), Term::NewFun(a)) => {
            // size is computed during encode, so compare all fields except size.
            assert_eq!(e.arity, a.arity, "NewFun.arity mismatch");
            assert_eq!(e.uniq, a.uniq, "NewFun.uniq mismatch");
            assert_eq!(e.index, a.index, "NewFun.index mismatch");
            assert_eq!(e.num_free(), a.num_free(), "NewFun.num_free mismatch");
            assert_eq!(e.module, a.module, "NewFun.module mismatch");
            assert_eq!(e.old_index, a.old_index, "NewFun.old_index mismatch");
            assert_eq!(e.old_uniq, a.old_uniq, "NewFun.old_uniq mismatch");
            assert_eq!(e.pid, a.pid, "NewFun.pid mismatch");
            assert_eq!(
                e.free_vars.len(),
                a.free_vars.len(),
                "NewFun.free_vars length mismatch"
            );
            for (ev, av) in e.free_vars.iter().zip(a.free_vars.iter()) {
                assert_terms_equal(ev, av);
            }
        }
        (Term::Tuple(ee), Term::Tuple(ae)) => {
            assert_eq!(ee.len(), ae.len(), "Tuple length mismatch");
            for (ev, av) in ee.iter().zip(ae.iter()) {
                assert_terms_equal(ev, av);
            }
        }
        (
            Term::List {
                elements: ee,
                tail: et,
            },
            Term::List {
                elements: ae,
                tail: at,
            },
        ) => {
            assert_eq!(ee.len(), ae.len(), "List element count mismatch");
            for (ev, av) in ee.iter().zip(ae.iter()) {
                assert_terms_equal(ev, av);
            }
            assert_terms_equal(et, at);
        }
        (Term::Map(ep), Term::Map(ap)) => {
            assert_eq!(ep.len(), ap.len(), "Map pair count mismatch");
            for ((ek, ev), (ak, av)) in ep.iter().zip(ap.iter()) {
                assert_terms_equal(ek, ak);
                assert_terms_equal(ev, av);
            }
        }
        (Term::NativeRecord(er), Term::NativeRecord(ar)) => {
            assert_eq!(er.module, ar.module, "NativeRecord.module mismatch");
            assert_eq!(er.name, ar.name, "NativeRecord.name mismatch");
            assert_eq!(
                er.is_exported, ar.is_exported,
                "NativeRecord.is_exported mismatch"
            );
            assert_eq!(
                er.fields.len(),
                ar.fields.len(),
                "NativeRecord field count mismatch"
            );
            for ((ef, ev), (af, av)) in er.fields.iter().zip(ar.fields.iter()) {
                assert_eq!(ef, af, "NativeRecord field name mismatch");
                assert_terms_equal(ev, av);
            }
        }
        // Nil and an empty proper List are semantically equivalent:
        // STRING_EXT with len=0 decodes to Nil (OTP behaviour), and the
        // encoder normalises an empty List to NIL_EXT. Both directions
        // produce the same wire bytes.
        (Term::Nil, Term::List { elements, tail }) | (Term::List { elements, tail }, Term::Nil)
            if elements.is_empty() && matches!(tail.as_ref(), Term::Nil) =>
        {
            // Nil <-> empty proper List: treat as equal.
        }
        _ => assert_eq!(expected, actual, "Term mismatch"),
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

proptest! {
    #![proptest_config(ProptestConfig {
        cases: 256,
        max_shrink_iters: 256,
        ..Default::default()
    })]

    #[test]
    fn roundtrip_leaf_terms(term in arb_term(0)) {
        assert_roundtrip(&term);
    }

    #[test]
    fn roundtrip_compound_terms(term in arb_term(3)) {
        assert_roundtrip(&term);
    }
}

// ---------------------------------------------------------------------------
// Spot-check specific shapes that the proptest generator may rarely hit.
// ---------------------------------------------------------------------------

#[test]
fn roundtrip_empty_tuple() {
    assert_roundtrip(&Term::Tuple(vec![]));
}

#[test]
fn roundtrip_nil() {
    assert_roundtrip(&Term::Nil);
}

#[test]
fn roundtrip_large_tuple() {
    // Arity >= 256 -> LARGE_TUPLE_EXT
    let elements: Vec<Term> = (0u16..=256u16).map(|_| Term::SmallInteger(42)).collect();
    assert_roundtrip(&Term::Tuple(elements));
}

#[test]
fn roundtrip_string_ext_heuristic() {
    // All SmallInteger elements, proper list -> STRING_EXT on the wire.
    let term = Term::List {
        elements: (0u8..=127u8).map(Term::SmallInteger).collect(),
        tail: Box::new(Term::Nil),
    };
    assert_roundtrip(&term);
}

#[test]
fn roundtrip_improper_list() {
    let term = Term::List {
        elements: vec![Term::SmallInteger(1), Term::SmallInteger(2)],
        tail: Box::new(Term::SmallInteger(3)),
    };
    assert_roundtrip(&term);
}

#[test]
fn roundtrip_large_bigint() {
    // 256 digits -> LARGE_BIG_EXT
    let digits: Vec<u8> = (0..256u32).map(|i| (i % 256) as u8).collect();
    let term = Term::BigInt(BigInt {
        sign: Sign::Positive,
        digits,
    });
    assert_roundtrip(&term);
}

#[test]
fn roundtrip_export() {
    let term = Term::Export(Export {
        module: "erlang".parse().unwrap(),
        function: "length".parse().unwrap(),
        arity: 1,
    });
    assert_roundtrip(&term);
}

#[test]
fn roundtrip_native_record() {
    let term = Term::native_record(NativeRecord {
        module: "foo".parse().unwrap(),
        name: "point".parse().unwrap(),
        is_exported: false,
        fields: vec![
            ("x".parse().unwrap(), Term::SmallInteger(10)),
            ("y".parse().unwrap(), Term::SmallInteger(20)),
        ],
    });
    assert_roundtrip(&term);
}

#[test]
fn roundtrip_integer_in_small_range() {
    // Term::Integer(n) where n is in 0..=255 encodes as INTEGER_EXT (tag 98),
    // not SMALL_INTEGER_EXT (tag 97). The round-trip must produce Term::Integer,
    // not Term::SmallInteger. The arb_integer strategy draws the full i32
    // domain; these spot-checks pin the boundary values explicitly.
    for n in [0i32, 1, 127, 255] {
        let term = Term::Integer(n);
        let encoded = encode_with_prefix(&term);
        let decoded = decode_with_prefix(&encoded).unwrap();
        assert_eq!(decoded, term, "Integer({n}) did not round-trip");
    }
}

#[test]
fn roundtrip_bigint_zero_digits() {
    // BigInt with an empty digits vector represents the value 0.
    let term = Term::BigInt(BigInt {
        sign: Sign::Positive,
        digits: vec![],
    });
    assert_roundtrip(&term);
}

#[test]
fn roundtrip_empty_list_equals_nil() {
    // The encoder normalises Term::List { elements: [], tail: Nil } to NIL_EXT.
    // When decoded, NIL_EXT produces Term::Nil. The assert_terms_equal helper
    // treats these as equivalent; this test makes the equivalence explicit.
    let term = Term::List {
        elements: vec![],
        tail: Box::new(Term::Nil),
    };
    let encoded = encode_with_prefix(&term);
    let decoded = decode_with_prefix(&encoded).unwrap();
    assert_terms_equal(&term, &decoded);
    assert_eq!(decoded, Term::Nil, "empty proper list should decode to Nil");
}

#[test]
fn roundtrip_empty_bitstring() {
    // An empty bitstring (`<<>>`) is wire-identical to an empty binary:
    // OTP encodes both as BINARY_EXT (tag 109) and, since OTP 29.0.5,
    // rejects a zero-byte BIT_BINARY_EXT on decode. So an in-memory
    // `BitBinary(empty)` encodes as BINARY_EXT and decodes back as a
    // plain empty `Binary` -- the two are the same BEAM value.
    let term = Term::BitBinary(BitBinary::new(vec![], 0).unwrap());
    let encoded = encode_with_prefix(&term);
    let decoded = decode_with_prefix(&encoded).expect("decode empty bitstring");
    assert_eq!(decoded, Term::Binary(vec![]));
}

// Without the `std` feature the crate has no zlib backend, so a
// COMPRESSED tag is rejected with the typed unavailable-support
// diagnostic instead of attempting decompression.
#[test]
#[cfg(not(feature = "std"))]
fn compressed_tag_reports_unavailable_zlib_without_std() {
    // COMPRESSED (tag 80) directly after the version byte; the
    // unavailable-support path rejects before reading the stream.
    let err = erly_etf::decode_with_prefix(&[131, 80]).unwrap_err();
    assert!(
        matches!(err, erly_etf::DecodeError::Decompress(_)),
        "expected Decompress, got {err:?}"
    );
    assert_eq!(
        err.to_string(),
        "COMPRESSED term not decoded: compressed ETF decoding requires the `std` feature"
    );
}
