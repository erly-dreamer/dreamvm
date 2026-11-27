// Round-trip property tests for `erly-persistent-term` BIF reply decoders.
//
// The BIF codec pattern is asymmetric: the codec encodes RPC *requests*
// and decodes RPC *replies*. OTP produces the reply Terms; there is no
// `encode(typed_value) -> Term` path here. The round-trip works reply-side:
//
//   build_term(x) -> parse_*_reply(term) == Ok(x)
//
// Four decoders are covered:
//   - `get_all`:     `Vec<(Term, Term)>` key-value pairs
//   - `get`:         `Option<Term>` (value or absent)
//   - `get_default`: `Term` pass-through (no structural change)
//   - `info`:        `PersistentTermInfo` from a two-key map
//
// The `info` decoder's `extract_nonneg_int` helper handles `SmallInteger`,
// `Integer`, and `BigInt` variants; the BigInt round-trip is particularly
// valuable because it exercises the multi-byte little-endian accumulation
// path that u32 / u64 values above i32::MAX use in practice (e.g. `memory`
// on a loaded node).

use erly_etf::{BigInt, Sign, Term};
use erly_inspect::persistent_term::{
    PersistentTermInfo, parse_get_all_reply, parse_get_default_reply, parse_get_reply,
    parse_info_reply,
};
use erly_symbols::Atom;
use proptest::prelude::*;

const GET_ALL: &str = "persistent_term:get/0";
const GET: &str = "persistent_term:get/1";
const INFO: &str = "persistent_term:info/0";

// ---------------------------------------------------------------------------
// Generators
// ---------------------------------------------------------------------------

fn arb_atom() -> impl Strategy<Value = Atom> {
    proptest::string::string_regex("[a-z_][a-z0-9_]{0,20}")
        .expect("valid regex")
        .prop_map(|s| s.parse::<Atom>().expect("atom fits OTP cap"))
}

/// Simple leaf Terms suitable as keys or values: atoms, small integers, and
/// raw binary blobs. We avoid recursive compound structures for speed.
fn arb_leaf_term() -> impl Strategy<Value = Term> {
    prop_oneof![
        arb_atom().prop_map(Term::Atom),
        any::<u8>().prop_map(Term::SmallInteger),
        (0i32..=i32::MAX).prop_map(Term::Integer),
        prop::collection::vec(any::<u8>(), 0..=16usize).prop_map(Term::Binary),
    ]
}

/// Build a `{Key, Value}` 2-tuple Term.
fn build_kv_tuple(key: &Term, value: &Term) -> Term {
    Term::Tuple(vec![key.clone(), value.clone()])
}

/// Build a proper-list Term of `{K, V}` 2-tuples for `get/0`.
/// Wrap a value in the 1-element proper list frame the peer-side
/// `lists:map` / `lists:zipwith` probes build around a successful read.
fn proper_list(elems: Vec<Term>) -> Term {
    Term::List {
        elements: elems,
        tail: Box::new(Term::Nil),
    }
}

/// Build the `get/0` reply: a proper list of `{K, V}` 2-tuples.
fn build_get_all_term(pairs: &[(Term, Term)]) -> Term {
    if pairs.is_empty() {
        return Term::Nil;
    }
    let elements: Vec<Term> = pairs.iter().map(|(k, v)| build_kv_tuple(k, v)).collect();
    Term::List {
        elements,
        tail: Box::new(Term::Nil),
    }
}

/// Build the `info/0` map reply: `#{count => N, memory => M}`.
///
/// OTP uses atom keys; values are `non_neg_integer()`. We encode the
/// two counters as integer Terms via `u64_to_term`.
fn build_info_map(count: u64, memory: u64) -> Term {
    let count_key = Term::Atom(Atom::from_utf8(b"count").expect("atom"));
    let memory_key = Term::Atom(Atom::from_utf8(b"memory").expect("atom"));
    Term::Map(vec![
        (count_key, u64_to_term(count)),
        (memory_key, u64_to_term(memory)),
    ])
}

/// Encode a `u64` as the OTP wire Term the BEAM would return.
///
/// - 0..=255:          SmallInteger (u8)
/// - 256..=i32::MAX:   Integer (i32)
/// - > i32::MAX:       BigInt with Sign::Positive, little-endian bytes
///
/// This mirrors how OTP's `term_to_binary/1` represents non-negative
/// integers, and exercises `extract_nonneg_int`'s BigInt path for large
/// `memory` values common on loaded nodes.
fn u64_to_term(n: u64) -> Term {
    if n <= 255 {
        Term::SmallInteger(n as u8)
    } else if n <= i32::MAX as u64 {
        Term::Integer(n as i32)
    } else {
        // Little-endian base-256 digits.
        let mut remaining = n;
        let mut digits = Vec::new();
        while remaining > 0 {
            digits.push((remaining & 0xFF) as u8);
            remaining >>= 8;
        }
        Term::BigInt(BigInt {
            sign: Sign::Positive,
            digits,
        })
    }
}

// ---------------------------------------------------------------------------
// Round-trip tests
// ---------------------------------------------------------------------------

proptest! {

    /// `get/0` (get_all) round-trip: arbitrary Vec<(Term,Term)> pairs ->
    /// proper-list of `{K,V}` tuples -> `parse_get_all_reply` -> assert
    /// pairs recovered unchanged.
    #[test]
    fn roundtrip_get_all(
        pairs in prop::collection::vec(
            (arb_leaf_term(), arb_leaf_term()),
            0..=8
        )
    ) {
        let term = build_get_all_term(&pairs);
        let decoded = parse_get_all_reply(term, GET_ALL)
            .unwrap_or_else(|e| panic!("decode failed for pairs {:?}: {e}", pairs));
        prop_assert_eq!(decoded, pairs);
    }

    /// `get/1` round-trip (present path): any leaf Term value is wrapped in
    /// the 1-element list frame the peer-side `lists:map` probe builds ->
    /// `parse_get_reply` -> Some(term). The frame is the discriminator, so
    /// even a value shaped like the badrpc envelope round-trips as data.
    #[test]
    fn roundtrip_get_present(value in arb_leaf_term()) {
        let term = proper_list(vec![value.clone()]);
        let decoded = parse_get_reply(term, GET)
            .unwrap_or_else(|e| panic!("decode failed for value {:?}: {e}", value));
        prop_assert_eq!(decoded, Some(value));
    }

    /// `get/2` (get_default) round-trip: any leaf Term wrapped in the
    /// `lists:zipwith` frame is returned as-is. (The decoder's typed-error
    /// path fires only for a bare badrpc envelope, which never appears
    /// inside the frame; the unit test
    /// `get_default_badrpc_surfaces_typed_error` covers that branch.)
    #[test]
    fn roundtrip_get_default(value in arb_leaf_term()) {
        let term = proper_list(vec![value.clone()]);
        let decoded = parse_get_default_reply(term, "persistent_term:get/2").unwrap();
        prop_assert_eq!(decoded, value);
    }

    /// `info/0` round-trip: arbitrary (count, memory) u64 pair -> build
    /// `#{count => N, memory => M}` map Term with `u64_to_term` encoding
    /// (exercising SmallInteger / Integer / BigInt paths) ->
    /// `parse_info_reply` -> assert PersistentTermInfo fields recovered.
    #[test]
    fn roundtrip_info(count in any::<u64>(), memory in any::<u64>()) {
        let term = build_info_map(count, memory);
        let decoded = parse_info_reply(term, INFO)
            .unwrap_or_else(|e| {
                panic!("decode failed for count={count} memory={memory}: {e}")
            });
        prop_assert_eq!(
            decoded,
            PersistentTermInfo { count, memory }
        );
    }
}
