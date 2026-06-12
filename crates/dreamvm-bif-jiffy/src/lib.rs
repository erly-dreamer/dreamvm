//! `dreamvm-bif-jiffy`: `jiffy:encode/1` and `jiffy:decode/1` via `serde_json`.
//!
//! ## What this crate is
//!
//! A DREAM NIF reimplementation of the `jiffy` JSON library
//! (<https://github.com/davisp/jiffy>). Provides `jiffy:encode/1` and
//! `jiffy:decode/1` as `#[bif]`-annotated Rust functions backed by `serde_json`.
//!
//! Demonstrates the nested-term-construction NIF pattern: Erlang terms flow in, a
//! JSON binary comes out (encode), or a JSON binary flows in and an Erlang term
//! tree comes out (decode).
//!
//! ## Term-JSON mapping (v0.3)
//!
//! | Erlang term                 | JSON                             |
//! |-----------------------------|----------------------------------|
//! | `integer`                   | number (integer)                 |
//! | `float`                     | number (float, via serde_json)   |
//! | `atom 'true'`               | `true`                           |
//! | `atom 'false'`              | `false`                          |
//! | `atom 'null'`               | `null`                           |
//! | other `atom`                | JSON string (atom name as UTF-8) |
//! | `binary` (UTF-8)            | JSON string                      |
//! | proper list `[T1, T2, ...]` | JSON array                       |
//! | `[]` (nil)                  | JSON array `[]`                  |
//! | `map` (string/atom keys)    | JSON object                      |
//!
//! JSON objects decode to `Repr::Map`; keys decode to `Binary` (not `Atom`).
//! See `decode.rs` for the key-asymmetry note.
//!
//! ## Deferred from v0.3
//!
//! - `jiffy:encode/2` and `jiffy:decode/2` (option-bearing variants). jiffy's option
//!   matrix is large and the v0.3 headline does not require it.
//! - Proplist `[{K, V}, ...]` -> JSON object encoding. Deferred to a follow-up sub-chunk.
//!
//! ## Layer
//!
//! Layer 6 (see ADR 0001 and `crates/xtask/src/main.rs::layer_map`). Depends on
//! `dreamvm-bif-traits` (layer 5), `dreamvm-term` (layer 4), and `dreamvm-error`
//! (layer 5). Does not depend on `dreamvm-interp`; the dependency flows the other way.
//!
//! ## Runtime stance
//!
//! Sans-io. Pure function calls; no I/O, no async, no `tokio`. Per ADR 0002.

mod decode;
mod encode;
mod jiffy_error;

use dreamvm_error::Exception;
use dreamvm_term::Term;

// Re-export cost constants for consumers (e.g. BIF_REGISTRY shims).
pub use decode::DECODE_COST;
pub use encode::ENCODE_COST;

// ---------------------------------------------------------------------------
// BIF entry point: jiffy:encode/1
// ---------------------------------------------------------------------------

/// `jiffy:encode/1` -- encode an Erlang term to a JSON binary.
///
/// ## Mapping
///
/// See the crate-level documentation for the term-to-JSON mapping table.
///
/// ## Errors
///
/// Raises structured jiffy-faithful `error:Reason` terms for terms that cannot
/// be represented in JSON: `{invalid_string, Bin}` for a non-UTF-8 binary,
/// `{invalid_object_member_key, Key}` for a non-string-like map key, and
/// `{invalid_ejson, Term}` for any other un-encodable term (tuple, fun, pid,
/// ref, port, bignum, improper-list tail). These match the inner reason terms
/// `jiffy`'s wrapper raises (see `jiffy_error`); never a bare `badarg`.
///
/// ## v0.3 deferral
///
/// The option-bearing variant `jiffy:encode/2` is deferred. See crate doc.
#[dreamvm_bif_macro::bif(module = "jiffy", name = "encode", arity = 1, cost = 10)]
pub fn bif_encode(term: Term) -> Result<Term, Exception> {
    encode::encode_term(term)
}

// ---------------------------------------------------------------------------
// BIF entry point: jiffy:decode/1
// ---------------------------------------------------------------------------

/// `jiffy:decode/1` -- decode a JSON binary to an Erlang term.
///
/// ## Input
///
/// The argument must be a `Binary` containing valid UTF-8 JSON. A non-binary
/// argument raises `error:invalid_argument`; malformed or non-UTF-8 JSON raises
/// `error:{Position, invalid_json}` (see `jiffy_error`).
///
/// ## Mapping
///
/// See the crate-level documentation for the JSON-to-term mapping table.
/// JSON strings decode to `Binary` (UTF-8 bytes), matching jiffy's default
/// behaviour (without the `return_maps` option).
///
/// ## Errors
///
/// Raises `error:invalid_argument` for non-binary input and
/// `error:{Position, invalid_json}` for non-UTF-8 bytes or malformed JSON.
///
/// ## v0.3 deferral
///
/// The option-bearing variant `jiffy:decode/2` is deferred. See crate doc.
#[dreamvm_bif_macro::bif(module = "jiffy", name = "decode", arity = 1, cost = 10)]
pub fn bif_decode(term: Term) -> Result<Term, Exception> {
    decode::decode_term(term)
}

// ---------------------------------------------------------------------------
// BIF registry and dispatch table
// ---------------------------------------------------------------------------

/// The v0.3 jiffy BIF function pointer type.
///
/// Matches the per-arity shim signature used by `dreamvm-bif-erlang`'s dispatch
/// table: a thin shim over the `_inner` function generated by `#[bif]`.
pub use dreamvm_error::BifFn;

/// A single jiffy BIF registration entry.
///
/// Carries the MFA identity, the reduction cost, and the function pointer.
pub struct BifEntry {
    /// The Erlang module: `"jiffy"`.
    pub module: &'static str,
    /// The function name.
    pub function: &'static str,
    /// The function arity.
    pub arity: u32,
    /// Reduction cost charged to the calling process.
    pub cost: u32,
    /// The BIF body function pointer (via per-arity shim).
    pub func: BifFn,
}

/// The v0.3 jiffy BIF registry.
///
/// Two entries: `jiffy:encode/1` and `jiffy:decode/1`. Suitable for consumption
/// by a unified BIF table at the interpreter layer.
pub static BIF_REGISTRY: &[BifEntry] = &[
    BifEntry {
        module: "jiffy",
        function: "encode",
        arity: 1,
        cost: ENCODE_COST,
        func: bif_encode_shim,
    },
    BifEntry {
        module: "jiffy",
        function: "decode",
        arity: 1,
        cost: DECODE_COST,
        func: bif_decode_shim,
    },
];

#[cfg(test)]
mod tests {
    use dreamvm_error::Exception;
    use dreamvm_term::{ReprOwned, ReprView, Term};

    use super::{bif_decode_inner, bif_encode_inner};

    // -----------------------------------------------------------------------
    // Helpers
    // -----------------------------------------------------------------------

    fn atom(s: &str) -> Term {
        let a: erly_symbols::Atom = s.parse().expect("valid atom");
        Term::atom(a)
    }

    fn binary(bytes: &[u8]) -> Term {
        Term::binary(bytes.to_vec())
    }

    fn list(elems: Vec<Term>) -> Term {
        elems
            .into_iter()
            .rev()
            .fold(Term::nil(), |tail, head| Term::cons(head, tail))
    }

    fn expect_binary(t: Term) -> Vec<u8> {
        match t.into_repr_owned() {
            ReprOwned::Binary(b) => b,
            other => panic!("expected Binary, got {other:?}"),
        }
    }

    fn expect_int(t: Term) -> i64 {
        match t.into_repr_owned() {
            ReprOwned::Int(n) => n,
            other => panic!("expected Int, got {other:?}"),
        }
    }

    fn expect_float(t: Term) -> f64 {
        match t.into_repr_owned() {
            ReprOwned::Float(v) => v,
            other => panic!("expected Float, got {other:?}"),
        }
    }

    fn expect_atom_str(t: Term) -> String {
        match t.into_repr_owned() {
            ReprOwned::Atom(a) => a.atom().as_str().to_string(),
            other => panic!("expected Atom, got {other:?}"),
        }
    }

    fn json_str(t: Term) -> String {
        String::from_utf8(expect_binary(t)).expect("valid UTF-8 JSON output")
    }

    /// Extract the reason term from an `error`-class exception, asserting the
    /// class is `error` (jiffy never raises `throw` or `exit`).
    fn error_reason(result: Result<Term, Exception>) -> Term {
        let exc = result.expect_err("expected an error-class exception");
        assert_eq!(
            exc.class.as_str(),
            "error",
            "jiffy errors are always class `error`, got {:?}",
            exc.class.as_str()
        );
        exc.value
    }

    /// `{atom_name, detail}` reason term.
    fn reason_tuple(atom_name: &str, detail: Term) -> Term {
        Term::tuple(vec![atom(atom_name), detail])
    }

    // -----------------------------------------------------------------------
    // encode tests
    // -----------------------------------------------------------------------

    #[test]
    fn encode_integer() {
        let result = bif_encode_inner(Term::from(42i64)).unwrap();
        assert_eq!(json_str(result), "42");
    }

    #[test]
    fn encode_negative_integer() {
        let result = bif_encode_inner(Term::from(-7i64)).unwrap();
        assert_eq!(json_str(result), "-7");
    }

    #[test]
    fn encode_float() {
        // Use 1.5 -- an exact binary fraction that serde_json serialises without
        // rounding, and unambiguous to clippy (not a known constant approximation).
        let result = bif_encode_inner(Term::from(1.5f64)).unwrap();
        let s = json_str(result);
        assert_eq!(s, "1.5");
    }

    #[test]
    fn encode_true() {
        let result = bif_encode_inner(atom("true")).unwrap();
        assert_eq!(json_str(result), "true");
    }

    #[test]
    fn encode_false() {
        let result = bif_encode_inner(atom("false")).unwrap();
        assert_eq!(json_str(result), "false");
    }

    #[test]
    fn encode_null() {
        let result = bif_encode_inner(atom("null")).unwrap();
        assert_eq!(json_str(result), "null");
    }

    #[test]
    fn encode_atom_as_string() {
        let result = bif_encode_inner(atom("hello")).unwrap();
        assert_eq!(json_str(result), "\"hello\"");
    }

    #[test]
    fn encode_binary_as_string() {
        let result = bif_encode_inner(binary(b"hello")).unwrap();
        assert_eq!(json_str(result), "\"hello\"");
    }

    #[test]
    fn encode_empty_list() {
        let result = bif_encode_inner(Term::nil()).unwrap();
        assert_eq!(json_str(result), "[]");
    }

    #[test]
    fn encode_list_of_integers() {
        let t = list(vec![Term::from(1i64), Term::from(2i64), Term::from(3i64)]);
        let result = bif_encode_inner(t).unwrap();
        assert_eq!(json_str(result), "[1,2,3]");
    }

    // Error-path coverage for encode (improper list, non-UTF-8 binary) lives in
    // the structured error-shape tests below, which pin the exact reason term.

    // -----------------------------------------------------------------------
    // decode tests
    // -----------------------------------------------------------------------

    #[test]
    fn decode_integer() {
        let result = bif_decode_inner(binary(b"42")).unwrap();
        assert_eq!(expect_int(result), 42);
    }

    #[test]
    fn decode_null() {
        let result = bif_decode_inner(binary(b"null")).unwrap();
        assert_eq!(expect_atom_str(result), "null");
    }

    #[test]
    fn decode_true() {
        let result = bif_decode_inner(binary(b"true")).unwrap();
        assert_eq!(expect_atom_str(result), "true");
    }

    #[test]
    fn decode_false() {
        let result = bif_decode_inner(binary(b"false")).unwrap();
        assert_eq!(expect_atom_str(result), "false");
    }

    #[test]
    fn decode_string_to_binary() {
        let result = bif_decode_inner(binary(b"\"hello\"")).unwrap();
        assert_eq!(expect_binary(result), b"hello");
    }

    #[test]
    fn decode_array_of_integers() {
        let result = bif_decode_inner(binary(b"[1,2,3]")).unwrap();
        let expected = list(vec![Term::from(1i64), Term::from(2i64), Term::from(3i64)]);
        assert_eq!(result, expected);
    }

    #[test]
    fn decode_empty_array() {
        let result = bif_decode_inner(binary(b"[]")).unwrap();
        assert_eq!(result, Term::nil());
    }

    // Error-path coverage for decode (invalid JSON, non-binary arg) lives in the
    // structured error-shape tests below, which pin the exact reason term.

    #[test]
    fn decode_float() {
        // Use 1.5 -- an exact binary fraction, avoids clippy::approx_constant.
        let result = bif_decode_inner(binary(b"1.5")).unwrap();
        let v = expect_float(result);
        assert!(
            (v - 1.5f64).abs() < f64::EPSILON,
            "decoded float should be 1.5"
        );
    }

    // -----------------------------------------------------------------------
    // Round-trip tests
    // -----------------------------------------------------------------------

    #[test]
    fn round_trip_integer() {
        let original = Term::from(42i64);
        let encoded = bif_encode_inner(original.clone()).unwrap();
        let decoded = bif_decode_inner(encoded).unwrap();
        assert_eq!(decoded, original);
    }

    #[test]
    fn round_trip_boolean() {
        for name in &["true", "false"] {
            let original = atom(name);
            let encoded = bif_encode_inner(original.clone()).unwrap();
            let decoded = bif_decode_inner(encoded).unwrap();
            assert_eq!(decoded, original, "round-trip failed for atom '{name}'");
        }
    }

    #[test]
    fn round_trip_null() {
        let original = atom("null");
        let encoded = bif_encode_inner(original.clone()).unwrap();
        let decoded = bif_decode_inner(encoded).unwrap();
        assert_eq!(decoded, original);
    }

    #[test]
    fn round_trip_binary_string() {
        let original = binary(b"hello");
        let encoded = bif_encode_inner(original.clone()).unwrap();
        let decoded = bif_decode_inner(encoded).unwrap();
        assert_eq!(decoded, original);
    }

    #[test]
    fn round_trip_list_of_integers() {
        let original = list(vec![Term::from(1i64), Term::from(2i64), Term::from(3i64)]);
        let encoded = bif_encode_inner(original.clone()).unwrap();
        let decoded = bif_decode_inner(encoded).unwrap();
        assert_eq!(decoded, original);
    }

    // -----------------------------------------------------------------------
    // Map encode / decode tests
    // -----------------------------------------------------------------------

    fn map(pairs: Vec<(Term, Term)>) -> Term {
        Term::map_from_pairs(pairs)
    }

    #[test]
    fn encode_empty_map() {
        let m = map(vec![]);
        let result = bif_encode_inner(m).unwrap();
        assert_eq!(json_str(result), "{}");
    }

    #[test]
    fn encode_map_with_binary_key() {
        // #{"a" => 1} encodes to {"a":1}
        let m = map(vec![(binary(b"a"), Term::from(1i64))]);
        let result = bif_encode_inner(m).unwrap();
        assert_eq!(json_str(result), r#"{"a":1}"#);
    }

    #[test]
    fn encode_map_with_atom_key() {
        // #{hello => 42} encodes to {"hello":42}
        let m = map(vec![(atom("hello"), Term::from(42i64))]);
        let result = bif_encode_inner(m).unwrap();
        assert_eq!(json_str(result), r#"{"hello":42}"#);
    }

    // Error-path coverage for an integer map key lives in the structured
    // error-shape tests below (encode_integer_map_key_reason_is_...).

    #[test]
    fn decode_json_object_to_map() {
        let result = bif_decode_inner(binary(br#"{"a":1}"#)).unwrap();
        let expected = map(vec![(binary(b"a"), Term::from(1i64))]);
        assert_eq!(result, expected);
    }

    #[test]
    fn decode_empty_json_object() {
        let result = bif_decode_inner(binary(b"{}")).unwrap();
        let expected = map(vec![]);
        assert_eq!(result, expected);
    }

    #[test]
    fn round_trip_map_values() {
        // Encode a binary-keyed map; decode it; values round-trip exactly.
        // Keys decode as Binary (not Atom) -- this is the documented asymmetry.
        let key = binary(b"x");
        let val = Term::from(99i64);
        let original = map(vec![(key.clone(), val.clone())]);
        let encoded = bif_encode_inner(original).unwrap();
        let decoded = bif_decode_inner(encoded).unwrap();
        // Key comes back as Binary; value is unchanged.
        let expected = map(vec![(key, val)]);
        assert_eq!(decoded, expected);
    }

    #[test]
    fn round_trip_atom_key_becomes_binary() {
        // Atom key encodes to a JSON string; decodes back as Binary, not Atom.
        let original = map(vec![(atom("foo"), Term::from(7i64))]);
        let encoded = bif_encode_inner(original).unwrap();
        let decoded = bif_decode_inner(encoded).unwrap();
        // The decoded key is Binary(b"foo"), not atom("foo").
        let expected = map(vec![(binary(b"foo"), Term::from(7i64))]);
        assert_eq!(decoded, expected);
    }

    // -----------------------------------------------------------------------
    // BigInt decode tests (post-mortem #C fix)
    //
    // Out-of-i64-range integer JSON tokens must decode to BigInt, not Float.
    // This tests the fix for the silent precision loss in v0.3.
    // -----------------------------------------------------------------------

    #[test]
    fn decode_large_integer_to_bigint() {
        // A 30-digit integer: 123456789012345678901234567890
        // This doesn't fit in i64 (max ~9.2e18), so it must decode to BigInt.
        let json = binary(b"123456789012345678901234567890");
        let result = bif_decode_inner(json).unwrap();
        assert!(
            result.is_bigint(),
            "30-digit integer should decode to BigInt, not Float"
        );
        // Verify the exact numeric value is preserved.
        use num_bigint::BigInt as NumBigInt;
        use std::str::FromStr;
        let expected = Term::bigint(NumBigInt::from_str("123456789012345678901234567890").unwrap());
        assert_eq!(result, expected, "BigInt value must be exact");
    }

    #[test]
    fn decode_negative_large_integer_to_bigint() {
        let json = binary(b"-123456789012345678901234567890");
        let result = bif_decode_inner(json).unwrap();
        assert!(
            result.is_bigint(),
            "negative 30-digit integer should decode to BigInt"
        );
    }

    #[test]
    fn decode_i64_max_decodes_to_that_integer() {
        // i64::MAX exceeds the narrow-Term `i61` immediate range (2^60), so it
        // decodes to a value-identical boxed `BigInt` rather than an immediate
        // small int -- exactly as OTP (whose small max is i60) bignums it. The
        // decoded VALUE is i64::MAX either way (ADR 0013 "i61 vs i60").
        use num_bigint::BigInt as NumBigInt;
        let json = binary(b"9223372036854775807");
        let result = bif_decode_inner(json).unwrap();
        assert_eq!(
            result,
            Term::bigint(NumBigInt::from(i64::MAX)),
            "i64::MAX must decode to the integer i64::MAX"
        );
        assert!(result.is_integer(), "decoded i64::MAX is an integer term");
    }

    #[test]
    fn decode_fractional_stays_float() {
        // A fractional number is not an integer; must stay Float.
        let json = binary(b"1.23456789012345678901234567890");
        let result = bif_decode_inner(json).unwrap();
        // Should be Float, not BigInt.
        assert!(
            matches!(result.view(), ReprView::Float(_)),
            "fractional number should decode to Float"
        );
    }

    // Error-path coverage for encoding a BigInt lives in the structured
    // error-shape tests below (encode_bigint_reason_is_invalid_ejson).

    // -----------------------------------------------------------------------
    // Structured error-shape tests
    //
    // jiffy's Erlang wrapper raises `error(Reason)` where Reason is the inner
    // detail term, never a bare `badarg`. A `try/catch error:{invalid_string,_}`
    // in pure-BEAM code must match. These tests pin the exact reason term so a
    // regression back to `badarg` (or a wrong reason atom) is caught.
    // -----------------------------------------------------------------------

    #[test]
    fn encode_non_utf8_binary_reason_is_invalid_string() {
        let bad_bytes = vec![0xFFu8, 0xFE];
        let reason = error_reason(bif_encode_inner(binary(&bad_bytes)));
        assert_eq!(
            reason,
            reason_tuple("invalid_string", binary(&bad_bytes)),
            "non-UTF-8 binary should raise error:{{invalid_string, Bin}}"
        );
    }

    #[test]
    fn encode_integer_map_key_reason_is_invalid_object_member_key() {
        let m = map(vec![(Term::from(1i64), Term::from(2i64))]);
        let reason = error_reason(bif_encode_inner(m));
        assert_eq!(
            reason,
            reason_tuple("invalid_object_member_key", Term::from(1i64)),
            "integer map key should raise error:{{invalid_object_member_key, Key}}"
        );
    }

    #[test]
    fn encode_improper_list_reason_is_invalid_ejson() {
        // Tail of the improper list is the offending term.
        let improper = Term::cons(Term::from(1i64), Term::from(2i64));
        let reason = error_reason(bif_encode_inner(improper));
        assert_eq!(
            reason,
            reason_tuple("invalid_ejson", Term::from(2i64)),
            "improper list should raise error:{{invalid_ejson, Tail}}"
        );
    }

    #[test]
    fn encode_tuple_reason_is_invalid_ejson() {
        let tup = Term::tuple(vec![Term::from(1i64), Term::from(2i64)]);
        let reason = error_reason(bif_encode_inner(tup.clone()));
        assert_eq!(
            reason,
            reason_tuple("invalid_ejson", tup),
            "tuple should raise error:{{invalid_ejson, Term}}"
        );
    }

    #[test]
    fn encode_bigint_reason_is_invalid_ejson() {
        use num_bigint::BigInt as NumBigInt;
        use std::str::FromStr;
        let big = Term::bigint(NumBigInt::from_str("123456789012345678901234567890").unwrap());
        let reason = error_reason(bif_encode_inner(big.clone()));
        assert_eq!(
            reason,
            reason_tuple("invalid_ejson", big),
            "BigInt should raise error:{{invalid_ejson, Term}}"
        );
    }

    #[test]
    fn decode_invalid_json_reason_is_invalid_json_tuple() {
        // The reason is {Position, invalid_json}: a 2-tuple whose second
        // element is the atom `invalid_json`. Position is serde_json's column
        // and is not byte-identical to jiffy, so we pin only the shape.
        let reason = error_reason(bif_decode_inner(binary(b"not json")));
        match reason.into_repr_owned() {
            ReprOwned::Tuple(elems) => {
                assert_eq!(elems.len(), 2, "invalid_json reason is a 2-tuple");
                assert!(
                    matches!(elems[0].view(), ReprView::Int(_)),
                    "position element should be an integer, got {:?}",
                    elems[0]
                );
                assert_eq!(
                    elems[1],
                    atom("invalid_json"),
                    "second element should be the atom invalid_json"
                );
            }
            other => panic!("expected {{Pos, invalid_json}} tuple, got {other:?}"),
        }
    }

    #[test]
    fn decode_non_binary_arg_reason_is_invalid_argument() {
        let reason = error_reason(bif_decode_inner(Term::from(42i64)));
        assert_eq!(
            reason,
            atom("invalid_argument"),
            "non-binary decode arg should raise error:invalid_argument"
        );
    }

    // -----------------------------------------------------------------------
    // Non-ASCII / Unicode pinning tests
    //
    // The stdlib sweep flagged "json:decode non-ASCII may block on bit-level
    // repr." The OTP `json` module is pure Erlang (out of this crate's scope);
    // these tests pin DREAM's jiffy BIF behavior on non-ASCII JSON inputs.
    //
    // serde_json handles UTF-8 as a native Rust String and decodes \uXXXX
    // escapes to their Unicode scalar value, then serialises back to UTF-8.
    // Both paths work correctly and produce UTF-8 Binary terms -- matching
    // jiffy's documented behavior (jiffy passes UTF-8 bytes through verbatim
    // without escaping non-ASCII on encode, and decodes UTF-8 JSON strings to
    // Erlang binaries containing the raw UTF-8 bytes).
    //
    // Probed against OTP 29 json:decode/1 for shape confirmation:
    //   json:decode(<<"\"café\"">>)  -> <<"café">> (raw UTF-8 bytes 99,97,102,195,169)
    //   json:decode(<<"\"\\u00e9\"">>) -> <<195,169>> (UTF-8 for U+00E9)
    // -----------------------------------------------------------------------

    #[test]
    fn decode_non_ascii_utf8_string() {
        // JSON: "café" -- raw UTF-8 bytes for the string in the JSON payload.
        // Expected: Binary containing the raw UTF-8 bytes [99,97,102,195,169].
        // Matches jiffy and OTP json:decode/1 behavior.
        let json_bytes: Vec<u8> = vec![b'"', b'c', b'a', b'f', 0xC3u8, 0xA9u8, b'"']; // "café" as UTF-8
        let result = bif_decode_inner(Term::binary(json_bytes)).unwrap();
        assert_eq!(
            expect_binary(result),
            vec![b'c', b'a', b'f', 0xC3u8, 0xA9u8],
            "decode of UTF-8 string should return raw UTF-8 bytes"
        );
    }

    #[test]
    fn decode_unicode_escape_sequence() {
        // JSON: "é" -- serde_json decodes the Unicode escape to char
        // U+00E9 (e-acute), then serialises to UTF-8 bytes [195, 169].
        // Matches jiffy behavior: JSON \uXXXX escapes decode to the
        // corresponding Unicode codepoint, represented as UTF-8 in the
        // returned binary.
        let json_bytes = b"\"\\u00e9\"";
        let result = bif_decode_inner(binary(json_bytes)).unwrap();
        assert_eq!(
            expect_binary(result),
            vec![0xC3u8, 0xA9u8],
            "\\u00e9 should decode to UTF-8 bytes for U+00E9 (é)"
        );
    }

    #[test]
    fn decode_emoji_utf8() {
        // JSON: U+1F600 (grinning face) as raw UTF-8 -- 4-byte sequence
        // 0xF0 0x9F 0x98 0x80. Verifies that 4-byte UTF-8 sequences are
        // handled correctly (serde_json handles all valid Unicode).
        let json_bytes: Vec<u8> = vec![b'"', 0xF0, 0x9F, 0x98, 0x80, b'"'];
        let result = bif_decode_inner(Term::binary(json_bytes)).unwrap();
        assert_eq!(
            expect_binary(result),
            vec![0xF0u8, 0x9F, 0x98, 0x80],
            "4-byte UTF-8 sequence (emoji) should round-trip correctly"
        );
    }

    #[test]
    fn encode_non_ascii_binary_as_string() {
        // Binary containing UTF-8 bytes for "café" encodes to JSON with those
        // bytes passed through verbatim (serde_json does not escape non-ASCII).
        // Expected JSON: "café" (raw UTF-8, not \\u-escaped).
        // This matches jiffy's default behavior (no force_utf8 option needed
        // for valid UTF-8 inputs).
        let cafe_bytes: Vec<u8> = vec![b'c', b'a', b'f', 0xC3u8, 0xA9u8];
        let result = bif_encode_inner(Term::binary(cafe_bytes)).unwrap();
        let json_out = expect_binary(result);
        // Expected: "café" as raw UTF-8 JSON bytes (34 = '"')
        let expected: Vec<u8> = vec![b'"', b'c', b'a', b'f', 0xC3u8, 0xA9u8, b'"'];
        assert_eq!(
            json_out, expected,
            "UTF-8 binary with non-ASCII bytes should encode without \\u-escaping"
        );
    }

    #[test]
    fn round_trip_non_ascii_binary() {
        // End-to-end: encode a UTF-8 binary with non-ASCII bytes, then decode
        // the JSON back. The bytes must survive the round-trip exactly.
        let cafe_bytes: Vec<u8> = vec![b'c', b'a', b'f', 0xC3u8, 0xA9u8];
        let original = Term::binary(cafe_bytes.clone());
        let encoded = bif_encode_inner(original).unwrap();
        let decoded = bif_decode_inner(encoded).unwrap();
        assert_eq!(
            expect_binary(decoded),
            cafe_bytes,
            "non-ASCII binary must survive encode -> decode round-trip"
        );
    }
}
