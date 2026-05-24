// Round-trip property tests for `rizer-global` BIF reply decoders.
//
// The BIF codec pattern is asymmetric: the codec encodes RPC *requests*
// and decodes RPC *replies*. There is no `encode(typed_value) -> Term` path
// here; OTP produces the reply Terms. The round-trip therefore works
// reply-side:
//
//   build_term(x) -> parse_*_reply(term) == Ok(x)
//
// Local helpers assemble the OTP reply Term shape from a typed value, then
// assert that the decoder recovers the original value unchanged. This
// exercises the full decoder path against the complete legal input space,
// not just the hand-curated unit-test cases.
//
// Two decoders are covered:
//   - `registered_names`: `Vec<Term>` (arbitrary list of name terms)
//   - `whereis_name`: `Option<Pid>` (pid or `undefined` atom)

use proptest::prelude::*;
use rizer_etf::{EtfFloat, Term};
use rizer_global::{parse_registered_names_reply, parse_whereis_name_reply};
use rizer_symbols::{Atom, Pid};

const REGISTERED_NAMES: &str = "global:registered_names";
const WHEREIS_NAME: &str = "global:whereis_name";

// ---------------------------------------------------------------------------
// Generators
// ---------------------------------------------------------------------------

fn arb_atom() -> impl Strategy<Value = Atom> {
    proptest::string::string_regex("[a-z_][a-z0-9_]{0,20}")
        .expect("valid regex")
        .prop_map(|s| s.parse::<Atom>().expect("atom fits OTP cap"))
}

fn arb_pid() -> impl Strategy<Value = Pid> {
    (arb_atom(), 0u32..=0x7FFF, 0u32..=0x1FFF, 1u32..=50u32)
        .prop_map(|(node, id, serial, creation)| Pid::new(node, id, serial, creation))
}

/// A name term: atom, integer, small tuple, binary, or finite float.
/// `global`'s names are arbitrary terms; the decoder passes them through
/// opaque. OTP allows any `term()` for global names (e.g. `{shard, 17}`).
fn arb_name_term() -> impl Strategy<Value = Term> {
    prop_oneof![
        arb_atom().prop_map(Term::Atom),
        any::<u8>().prop_map(Term::SmallInteger),
        any::<i32>().prop_map(Term::Integer),
        (arb_atom(), any::<i32>())
            .prop_map(|(a, n)| Term::Tuple(vec![Term::Atom(a), Term::Integer(n)])),
        prop::collection::vec(any::<u8>(), 0..8).prop_map(Term::Binary),
        any::<f64>()
            .prop_filter("finite f64", |f| f.is_finite())
            .prop_map(|f| Term::Float(EtfFloat::try_from(f).expect("finite"))),
    ]
}

/// Build the `[Name1, Name2, ...]` proper-list Term that OTP emits for
/// `registered_names/0`.
fn build_names_term(names: &[Term]) -> Term {
    if names.is_empty() {
        return Term::Nil;
    }
    Term::List {
        elements: names.to_vec(),
        tail: Box::new(Term::Nil),
    }
}

/// Build the term OTP emits for `whereis_name/1`:
/// - `Some(pid)` -> the bare `pid()` term
/// - `None`      -> the atom `undefined`
fn build_whereis_term(pid: Option<&Pid>) -> Term {
    match pid {
        Some(p) => Term::Pid(p.clone()),
        None => Term::Atom(Atom::from_utf8(b"undefined").expect("atom")),
    }
}

// ---------------------------------------------------------------------------
// Round-trip tests
// ---------------------------------------------------------------------------

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    /// `registered_names` round-trip: build a proper-list Term from an
    /// arbitrary Vec of name Terms, parse, assert the elements match.
    #[test]
    fn roundtrip_registered_names(names in prop::collection::vec(arb_name_term(), 0..=16)) {
        let term = build_names_term(&names);
        let decoded = parse_registered_names_reply(term, REGISTERED_NAMES)
            .unwrap_or_else(|e| panic!("decode failed for names {:?}: {e}", names));
        prop_assert_eq!(decoded, names);
    }

    /// `whereis_name` round-trip: Some(pid) -> Term::Pid -> parse -> Some(pid).
    #[test]
    fn roundtrip_whereis_name_pid(pid in arb_pid()) {
        let term = build_whereis_term(Some(&pid));
        let decoded = parse_whereis_name_reply(term, WHEREIS_NAME)
            .unwrap_or_else(|e| panic!("decode failed for pid {:?}: {e}", pid));
        prop_assert_eq!(decoded, Some(pid));
    }

    /// `whereis_name` round-trip: None -> atom `undefined` -> parse -> None.
    #[test]
    fn roundtrip_whereis_name_undefined(_dummy in Just(())) {
        let term = build_whereis_term(None);
        let decoded = parse_whereis_name_reply(term, WHEREIS_NAME)
            .unwrap_or_else(|e| panic!("decode failed for undefined: {e}"));
        prop_assert_eq!(decoded, None);
    }
}
