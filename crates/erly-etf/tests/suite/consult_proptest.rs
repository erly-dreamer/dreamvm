//! Property tests: `parse_term(format!("{printed}.").as_bytes()) == Ok(t)`
//! with `printed = print_term(t)`, for parser-producible terms, excluding
//! `Term::Map` (see scope doc Open Q on map equality). The appended period
//! is the terminator `parse_term` requires; `print_term` deliberately
//! emits none.
//!
//! The generator produces the parser's leaf terms (atom, small integer,
//! integer, bigint, float, binary, bitbinary with canonical trailing
//! zeroed bits, nil) and nests them into tuples, proper lists, and
//! canonical improper lists with non-list tails.
//!
//! Maps are excluded because `Term::Map(Vec<(Term, Term)>)` uses order-
//! sensitive equality in erly-etf but OTP maps are order-insensitive.
//! The round-trip for maps is covered by per-shape unit tests instead.

use erly_etf::consult::{Term, parse_term, print_term};
use erly_etf::{BigInt, BitBinary, EtfFloat, Sign};
use erly_symbols::Atom;
use proptest::prelude::*;

// ---------------------------------------------------------------------------
// Term generator
// ---------------------------------------------------------------------------

/// Maximum nesting depth to avoid stack overflows in recursive generators.
const MAX_DEPTH: u32 = 4;

/// Maximum collection size.
const MAX_SIZE: usize = 8;

fn atom_strategy() -> impl Strategy<Value = Term> {
    // Generate valid unquoted bare atoms: lowercase start, body may include
    // uppercase, digits, underscore, and `@` (per the lexer's lex_atom rule).
    // The body character class was once `[a-z][a-z0-9_]{0,10}`, which
    // missed uppercase body characters and `@`.
    "[a-z][a-zA-Z0-9_@]{0,10}".prop_map(|s| Term::Atom(Atom::from_utf8(s.as_bytes()).unwrap()))
}

fn small_integer_strategy() -> impl Strategy<Value = Term> {
    (0u8..=255u8).prop_map(Term::SmallInteger)
}

fn integer_strategy() -> impl Strategy<Value = Term> {
    // i32 range outside 0..=255
    prop_oneof![
        (256i32..=i32::MAX).prop_map(Term::Integer),
        (i32::MIN..=-1i32).prop_map(Term::Integer),
    ]
}

fn bigint_strategy() -> impl Strategy<Value = Term> {
    // Positive and negative bignums: values i32::MAX + 1 up to 2^40.
    prop_oneof![
        (2_147_483_648i64..=1_099_511_627_775i64).prop_map(|v| {
            let mut digits = Vec::new();
            let mut mag = v as u64;
            while mag > 0 {
                digits.push((mag & 0xFF) as u8);
                mag >>= 8;
            }
            Term::BigInt(BigInt {
                sign: Sign::Positive,
                digits,
            })
        }),
        (-1_099_511_627_775i64..=-2_147_483_649i64).prop_map(|v| {
            let mut digits = Vec::new();
            let mut mag = (-v) as u64;
            while mag > 0 {
                digits.push((mag & 0xFF) as u8);
                mag >>= 8;
            }
            Term::BigInt(BigInt {
                sign: Sign::Negative,
                digits,
            })
        }),
    ]
}

fn float_strategy() -> impl Strategy<Value = Term> {
    // Only finite floats; NaN/Inf are not Erlang term literals.
    // The range extends beyond -1e15..=1e15 to cover -0.0, subnormals,
    // and near-MAX magnitudes.
    prop_oneof![
        // General range -- bulk of values.
        (-1e15f64..=1e15f64)
            .prop_filter("must be finite", |f| f.is_finite())
            .prop_map(|f| Term::Float(EtfFloat::try_from(f).unwrap())),
        // Signed zero.
        Just(Term::Float(EtfFloat::try_from(-0.0_f64).unwrap())),
        Just(Term::Float(EtfFloat::try_from(0.0_f64).unwrap())),
        // Subnormals: smallest positive subnormal = 5e-324 (f64::MIN_POSITIVE / 2^52).
        Just(Term::Float(EtfFloat::try_from(5e-324_f64).unwrap())),
        // Near-MAX values.
        Just(Term::Float(EtfFloat::try_from(1.0e300_f64).unwrap())),
        Just(Term::Float(EtfFloat::try_from(-1.0e300_f64).unwrap())),
    ]
}

fn binary_strategy() -> impl Strategy<Value = Term> {
    proptest::collection::vec(any::<u8>(), 0..MAX_SIZE).prop_map(Term::Binary)
}

/// Non-byte-aligned bitstrings. The parser only ever produces *canonical*
/// `BitBinary`s -- the trailing (non-significant) bits of the final byte are
/// zero, because construction packs bits MSB-first. Restrict generation to
/// that canonical shape (mask off the trailing bits) so the print -> parse
/// round trip is reachable, exactly as the improper-list strategy restricts
/// to parser-reachable shapes.
fn bitbinary_strategy() -> impl Strategy<Value = Term> {
    (
        proptest::collection::vec(any::<u8>(), 1..MAX_SIZE),
        1u8..=7u8,
    )
        .prop_map(|(mut bytes, bits)| {
            // Zero the non-significant low bits of the final byte.
            let last = bytes.len() - 1;
            let keep = 0xFFu8 << (8 - bits);
            bytes[last] &= keep;
            Term::BitBinary(BitBinary::new(bytes, bits).unwrap())
        })
}

fn nil_strategy() -> impl Strategy<Value = Term> {
    Just(Term::Nil)
}

/// Leaf term (no recursion).
fn leaf_strategy() -> impl Strategy<Value = Term> {
    prop_oneof![
        atom_strategy(),
        small_integer_strategy(),
        integer_strategy(),
        bigint_strategy(),
        float_strategy(),
        binary_strategy(),
        bitbinary_strategy(),
        nil_strategy(),
    ]
}

/// Recursive term strategy with bounded depth.
fn term_strategy() -> impl Strategy<Value = Term> {
    leaf_strategy().prop_recursive(MAX_DEPTH, 64, MAX_SIZE as u32, |inner| {
        prop_oneof![
            // Tuple
            proptest::collection::vec(inner.clone(), 0..MAX_SIZE).prop_map(Term::Tuple),
            // Proper list
            proptest::collection::vec(inner.clone(), 1..MAX_SIZE).prop_map(|elements| {
                Term::List {
                    elements,
                    tail: Box::new(Term::Nil),
                }
            }),
            // Improper list. The tail must NOT be list-shaped (`Nil` or
            // `List`): OTP's `erl_parse` flattens a list-shaped tail via cons
            // semantics, so `[1 | [2]]` parses as the proper list `[1, 2]`,
            // not an improper list with a list tail. Such terms are therefore
            // not reachable from parsing and would (correctly) fail the
            // print -> parse -> equal round-trip. Restrict generation to the
            // canonical improper shape: a non-list tail.
            (
                proptest::collection::vec(inner.clone(), 1..MAX_SIZE),
                inner
                    .clone()
                    .prop_filter("improper-list tail must not be list-shaped", |t| {
                        !matches!(t, Term::Nil | Term::List { .. })
                    })
            )
                .prop_map(|(elements, tail)| Term::List {
                    elements,
                    tail: Box::new(tail),
                }),
        ]
    })
}

// ---------------------------------------------------------------------------
// Round-trip property
// ---------------------------------------------------------------------------

proptest! {
    #![proptest_config(ProptestConfig::with_cases(500))]

    #[test]
    fn round_trip(term in term_strategy()) {
        let printed = print_term(&term);
        // Append period so parse_term can consume it.
        let source = format!("{printed}.");
        let parsed = parse_term(source.as_bytes());
        prop_assert!(
            parsed.as_ref() == Ok(&term),
            "round-trip failed: printed={:?} parsed={:?}",
            printed,
            parsed,
        );
    }
}
