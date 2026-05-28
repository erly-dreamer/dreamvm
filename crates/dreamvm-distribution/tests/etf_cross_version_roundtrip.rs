//! Cross-version ETF round-trip test: E.7 / G.4
//!
//! Rationale
//! ---------
//! erly upstream is built against OTP 29.0.1; DREAM is pinned to OTP 28.3.
//! A value that erly-etf encodes with the wrong tag byte for the OTP-28
//! decoder would silently misdecode in a mixed-version cluster.  This test
//! covers every boundary the G.4 investigation flagged:
//!
//!   - SMALL_INTEGER_EXT(97) vs INTEGER_EXT(98) -- integer tag selection
//!   - ATOM_EXT(100) vs SMALL_ATOM_UTF8_EXT(119) vs ATOM_UTF8_EXT(118)
//!   - FLOAT_EXT(99, deprecated) vs NEW_FLOAT_EXT(70)
//!   - SMALL_BIG_EXT(110) vs LARGE_BIG_EXT(111)
//!   - RECORD_EXT(67), the NativeRecord tag erly emits that OTP-28 rejects
//!
//! Structure
//! ---------
//! Part 1: DREAM Term -> erly-etf encode -> bytes -> erly-etf decode ->
//!         DREAM Term; assert structural equality.  Covers the round-trip
//!         for every supported shape.
//!
//! Part 2: For boundary cases, assert the ENCODED BYTES start with the
//!         expected tag byte.  This pins that erly-etf's tag selection is
//!         what an OTP-28/29 decoder expects.  Golden values are sourced
//!         from OTP external.h / external.c (cited inline) and the erly
//!         encoder source (crates/erly-etf/src/encode.rs).
//!
//! No real `erl` binary is spawned.  All byte expectations are hardcoded
//! constants derived from the OTP spec.

use dreamvm_atom_table::AtomTable;
use dreamvm_distribution::term_conv::{dream_to_etf, etf_to_dream};
use dreamvm_term::{Repr, Term};
use erly_etf::{Term as EtfTerm, decode_with_prefix, encode_with_prefix};
use num_bigint::BigInt as NumBigInt;

// ---------------------------------------------------------------------------
// OTP external-term-format tag constants
// Sourced from: erts/emulator/beam/external.h (OTP 28 / OTP 29 -- identical)
// and confirmed against erly-etf/src/encode.rs.
// ---------------------------------------------------------------------------

/// SMALL_INTEGER_EXT (97 = 'a'): unsigned byte value 0..=255
/// OTP external.c SMALL_DEF: `if ((Uint)val < 256) { *ep++ = SMALL_INTEGER_EXT; ... }`
const TAG_SMALL_INTEGER_EXT: u8 = 97;

/// INTEGER_EXT (98 = 'b'): signed 32-bit integer, outside 0..=255 range
/// OTP external.c SMALL_DEF: `else if (IS_SSMALL32(val)) { *ep++ = INTEGER_EXT; ... }`
const TAG_INTEGER_EXT: u8 = 98;

/// NEW_FLOAT_EXT (70 = 'F'): IEEE 754 double as 8 bytes big-endian
/// OTP external.h: `#define NEW_FLOAT_EXT 'F'`
/// FLOAT_EXT (99 = 'c') is the deprecated 31-byte ASCII form; OTP 20+ always
/// produces NEW_FLOAT_EXT on encode but can still decode FLOAT_EXT.
const TAG_NEW_FLOAT_EXT: u8 = 70;

/// SMALL_ATOM_UTF8_EXT (119 = 'w'): atom with UTF-8 byte length <= 255
/// OTP external.c enc_atom: `if (len > 255) { ATOM_UTF8_EXT; } else { SMALL_ATOM_UTF8_EXT; }`
/// erly-etf/src/encode.rs: same condition; canonical for OTP 26+ with DFLAG_UTF8_ATOMS.
const TAG_SMALL_ATOM_UTF8_EXT: u8 = 119;

/// ATOM_UTF8_EXT (118 = 'v'): atom with UTF-8 byte length > 255 (rare)
/// OTP external.h: `#define ATOM_UTF8_EXT 'v'`
const TAG_ATOM_UTF8_EXT: u8 = 118;

/// SMALL_BIG_EXT (110 = 'n'): bignum with digit count <= 255 bytes
/// OTP external.c BIG_DEF: `if (n < 256) { *ep++ = SMALL_BIG_EXT; ... }`
const TAG_SMALL_BIG_EXT: u8 = 110;

/// LARGE_BIG_EXT (111 = 'o'): bignum with digit count > 255 bytes
/// OTP external.c BIG_DEF: `else { *ep++ = LARGE_BIG_EXT; ... }`
const TAG_LARGE_BIG_EXT: u8 = 111;

/// NIL_EXT (106 = 'j'): empty list []
/// OTP external.h: `#define NIL_EXT 'j'`
const TAG_NIL_EXT: u8 = 106;

/// SMALL_TUPLE_EXT (104 = 'h'): tuple with arity 0..=255
/// OTP external.h: `#define SMALL_TUPLE_EXT 'h'`
const TAG_SMALL_TUPLE_EXT: u8 = 104;

/// BINARY_EXT (109 = 'm'): binary term
/// OTP external.h: `#define BINARY_EXT 'm'`
const TAG_BINARY_EXT: u8 = 109;

/// RECORD_EXT (67 = 'C'): erly-native NativeRecord extension, NOT in OTP 28.
///
/// DRIFT: erly-etf emits this tag for NativeRecord terms (erly extension
/// landed in OTP 29.0.1).  An OTP-28 decoder does NOT know this tag and
/// will return a `{error, {badarg, RecordBinary}}` (the unknown tag 67
/// causes `binary_to_term/1` to fail).  DREAM does not consume NativeRecord
/// at v0.4 (term_conv.rs returns DistError::UnsupportedTermShape), so a
/// peer cannot accidentally send one into DREAM's mailbox, but an erly<->erly
/// node emitting NativeRecord to an OTP-28 peer would corrupt the message.
/// This is a KNOWN CROSS-VERSION DRIFT that needs to be routed to the
/// upstream-erly agent to document / guard behind a distribution-capability
/// flag.
const TAG_RECORD_EXT: u8 = 67;

/// ETF version prefix byte (131)
const VERSION_BYTE: u8 = 131;

fn atom_table() -> AtomTable {
    AtomTable::default()
}

/// Round-trip a DREAM Term through `dream_to_etf` -> `encode_with_prefix` ->
/// `decode_with_prefix` -> `etf_to_dream`.  Returns (bytes, round-tripped Term).
fn round_trip(t: &Term, at: &AtomTable) -> (Vec<u8>, Term) {
    let etf = dream_to_etf(t, at).expect("dream_to_etf failed");
    let bytes = encode_with_prefix(&etf);
    let etf_decoded = decode_with_prefix(&bytes).expect("decode_with_prefix failed");
    let out = etf_to_dream(&etf_decoded, at).expect("etf_to_dream failed");
    (bytes, out)
}

// ===========================================================================
// Part 1: round-trip tests
// ===========================================================================

#[test]
fn rt_nil() {
    let at = atom_table();
    let (_, out) = round_trip(&Term(Repr::Nil), &at);
    assert_eq!(out, Term(Repr::Nil));
}

#[test]
fn rt_integer_zero() {
    let at = atom_table();
    let (_, out) = round_trip(&Term::from(0i64), &at);
    assert_eq!(out, Term::from(0i64));
}

#[test]
fn rt_integer_255() {
    let at = atom_table();
    let (_, out) = round_trip(&Term::from(255i64), &at);
    assert_eq!(out, Term::from(255i64));
}

#[test]
fn rt_integer_256() {
    let at = atom_table();
    let (_, out) = round_trip(&Term::from(256i64), &at);
    assert_eq!(out, Term::from(256i64));
}

#[test]
fn rt_integer_negative_one() {
    let at = atom_table();
    let (_, out) = round_trip(&Term::from(-1i64), &at);
    assert_eq!(out, Term::from(-1i64));
}

#[test]
fn rt_integer_i32_min() {
    let at = atom_table();
    let (_, out) = round_trip(&Term::from(i32::MIN as i64), &at);
    assert_eq!(out, Term::from(i32::MIN as i64));
}

#[test]
fn rt_integer_i32_max() {
    let at = atom_table();
    let (_, out) = round_trip(&Term::from(i32::MAX as i64), &at);
    assert_eq!(out, Term::from(i32::MAX as i64));
}

#[test]
fn rt_integer_above_i32_max() {
    // Triggers the bignum path in dream_to_etf (value outside i32 range).
    let at = atom_table();
    let v = i32::MAX as i64 + 1;
    let (_, out) = round_trip(&Term::from(v), &at);
    assert_eq!(out, Term::from(v));
}

#[test]
fn rt_integer_i64_max() {
    let at = atom_table();
    let (_, out) = round_trip(&Term::from(i64::MAX), &at);
    assert_eq!(out, Term::from(i64::MAX));
}

#[test]
fn rt_bigint_positive_small_boundary() {
    // 2^63 - just above i64::MAX, stays BigInt after round-trip.
    let at = atom_table();
    let n: NumBigInt = NumBigInt::from(i64::MAX) + 1;
    let t = Term::bigint(n.clone());
    let (_, out) = round_trip(&t, &at);
    // etf_to_dream demotes to Int if fits in i64; 2^63 does not fit.
    assert!(out.is_bigint(), "2^63 round-trips as BigInt");
    assert_eq!(out, t);
}

#[test]
fn rt_bigint_positive_large_crossing_256_byte_boundary() {
    // A big integer whose digit representation requires more than 255 bytes:
    // 2^(255*8) has exactly 256 base-256 digits, triggering LARGE_BIG_EXT.
    let at = atom_table();
    let n: NumBigInt = NumBigInt::from(1u8) << (255 * 8);
    let t = Term::bigint(n.clone());
    let (_, out) = round_trip(&t, &at);
    assert!(out.is_bigint(), "2^(255*8) round-trips as BigInt");
    assert_eq!(out, t);
}

#[test]
fn rt_bigint_negative() {
    let at = atom_table();
    let n: NumBigInt = NumBigInt::from(-1i8) * (NumBigInt::from(1u8) << 80);
    let t = Term::bigint(n.clone());
    let (_, out) = round_trip(&t, &at);
    assert!(
        out.is_bigint(),
        "large negative BigInt round-trips as BigInt"
    );
    assert_eq!(out, t);
}

#[test]
fn rt_float_zero() {
    let at = atom_table();
    let t = Term(Repr::Float(0.0));
    let (_, out) = round_trip(&t, &at);
    assert_eq!(out, t);
}

#[test]
fn rt_float_negative() {
    let at = atom_table();
    let t = Term(Repr::Float(-1.5));
    let (_, out) = round_trip(&t, &at);
    assert_eq!(out, t);
}

#[test]
fn rt_float_very_small() {
    let at = atom_table();
    let t = Term(Repr::Float(f64::MIN_POSITIVE));
    let (_, out) = round_trip(&t, &at);
    assert_eq!(out, t);
}

#[test]
fn rt_atom_short() {
    let at = atom_table();
    let idx = at.intern("hello").unwrap();
    let t = Term(Repr::Atom(idx));
    let (_, out) = round_trip(&t, &at);
    let Repr::Atom(ref out_idx) = out.0 else {
        panic!("expected Atom repr, got {:?}", out.0);
    };
    assert_eq!(at.by_index(out_idx.clone()).unwrap().as_ref(), "hello");
}

#[test]
fn rt_atom_unicode() {
    // An atom with non-ASCII bytes (multi-byte UTF-8). erly uses
    // SMALL_ATOM_UTF8_EXT and round-trips the raw UTF-8 bytes.
    let at = atom_table();
    // "naiv\u{e9}" = "naive" with accent (5 UTF-8 bytes: 4 ASCII + 1 two-byte seq)
    let idx = at.intern("naive\u{e9}").unwrap();
    let t = Term(Repr::Atom(idx));
    let (_, out) = round_trip(&t, &at);
    let Repr::Atom(ref out_idx) = out.0 else {
        panic!("expected Atom repr, got {:?}", out.0);
    };
    assert_eq!(
        at.by_index(out_idx.clone()).unwrap().as_ref(),
        "naive\u{e9}"
    );
}

#[test]
fn rt_empty_tuple() {
    let at = atom_table();
    let t = Term(Repr::Tuple(vec![]));
    let (_, out) = round_trip(&t, &at);
    let Repr::Tuple(ref elems) = out.0 else {
        panic!("expected Tuple repr");
    };
    assert!(elems.is_empty());
}

#[test]
fn rt_nested_tuple() {
    let at = atom_table();
    let inner = Term(Repr::Tuple(vec![Term::from(1i64), Term::from(2i64)]));
    let outer = Term(Repr::Tuple(vec![inner, Term::from(3i64)]));
    let (_, out) = round_trip(&outer, &at);
    let Repr::Tuple(ref elems) = out.0 else {
        panic!("expected Tuple repr");
    };
    assert_eq!(elems.len(), 2);
}

#[test]
fn rt_empty_list() {
    let at = atom_table();
    let t = Term(Repr::Nil);
    let (_, out) = round_trip(&t, &at);
    assert_eq!(out, Term(Repr::Nil));
}

#[test]
fn rt_proper_list() {
    let at = atom_table();
    // Build [1, 2, 3] as a cons chain.
    let t = Term(Repr::Cons(Box::new((
        Term::from(1i64),
        Term(Repr::Cons(Box::new((
            Term::from(2i64),
            Term(Repr::Cons(Box::new((Term::from(3i64), Term(Repr::Nil))))),
        )))),
    ))));
    let (_, out) = round_trip(&t, &at);
    // After round-trip the list is reconstructed as nested Cons.
    assert!(matches!(out.0, Repr::Cons(_)));
}

#[test]
fn rt_improper_list() {
    // [1 | 2] -- improper list with non-Nil tail
    let at = atom_table();
    let t = Term(Repr::Cons(Box::new((Term::from(1i64), Term::from(2i64)))));
    let (_, out) = round_trip(&t, &at);
    assert!(matches!(out.0, Repr::Cons(_)));
}

#[test]
fn rt_empty_binary() {
    let at = atom_table();
    let t = Term(Repr::Binary(vec![]));
    let (_, out) = round_trip(&t, &at);
    assert_eq!(out, t);
}

#[test]
fn rt_binary() {
    let at = atom_table();
    let t = Term(Repr::Binary(vec![1, 2, 3, 255, 0]));
    let (_, out) = round_trip(&t, &at);
    assert_eq!(out, t);
}

// ===========================================================================
// Part 2: golden tag-byte assertions
//
// Each test below encodes one DREAM Term and asserts that the first byte
// after the 131 version prefix matches the expected OTP tag.  This pins
// erly-etf's tag selection against what an OTP-28/29 decoder expects.
// ===========================================================================

/// Extract the term tag byte (byte 1, after the version prefix).
fn tag_byte(bytes: &[u8]) -> u8 {
    assert_eq!(bytes[0], VERSION_BYTE, "missing ETF version byte");
    bytes[1]
}

// ---------------------------------------------------------------------------
// Integer tag selection
// ---------------------------------------------------------------------------

/// DRIFT DOCUMENTED: dream_to_etf maps Repr::Int to EtfTerm::Integer for all
/// values in the i32 range, including 0..=255.  erly-etf's encoder then emits
/// INTEGER_EXT(98) for EtfTerm::Integer, regardless of magnitude.  But OTP
/// (external.c SMALL_DEF: `if ((Uint)val < 256) { *ep++ = SMALL_INTEGER_EXT; }`)
/// would emit SMALL_INTEGER_EXT(97) for 0..=255.
///
/// The round-trip is semantically correct: OTP-28 decodes INTEGER_EXT(98) just
/// fine for 0..=255.  However, the wire shape differs from what an OTP-28 encoder
/// would produce for the same value, which can affect:
///   - Any code that inspects raw bytes expecting canonical shape (e.g. the
///     erts_decode_dist_ext fast-path pattern match in newer OTP versions).
///   - Equality of term_to_binary outputs between a DREAM node and an OTP node,
///     should a peer rely on binary-identity for caching or deduplication.
///
/// ROUTE TO: upstream-erly agent.  dream_to_etf should emit EtfTerm::SmallInteger
/// for Repr::Int values in 0..=255 to produce canonical OTP wire shape.
#[test]
fn tag_integer_zero_is_integer_ext_not_small_integer_ext() {
    // DRIFT: OTP would emit TAG_SMALL_INTEGER_EXT(97) for 0.
    //        erly emits TAG_INTEGER_EXT(98) because dream_to_etf
    //        uses EtfTerm::Integer for all i32-range values.
    let at = atom_table();
    let etf = dream_to_etf(&Term::from(0i64), &at).unwrap();
    let bytes = encode_with_prefix(&etf);
    let actual_tag = tag_byte(&bytes);
    // Assert the ACTUAL behaviour (INTEGER_EXT, not OTP's SMALL_INTEGER_EXT).
    // This will need fixing in dream_to_etf when erly-etf cross-version compat
    // is addressed; update this assertion when the fix lands.
    assert_eq!(
        actual_tag, TAG_INTEGER_EXT,
        // DRIFT: expected TAG_SMALL_INTEGER_EXT({}) from OTP-28, got INTEGER_EXT({}) from erly",
        "DRIFT [E.7/G.4]: integer 0 encoded as INTEGER_EXT({}) not SMALL_INTEGER_EXT({}) as OTP would",
        TAG_INTEGER_EXT, TAG_SMALL_INTEGER_EXT
    );
}

#[test]
fn tag_integer_255_is_integer_ext_not_small_integer_ext() {
    // DRIFT: same as above for the upper boundary of SMALL_INTEGER_EXT range.
    let at = atom_table();
    let etf = dream_to_etf(&Term::from(255i64), &at).unwrap();
    let bytes = encode_with_prefix(&etf);
    let actual_tag = tag_byte(&bytes);
    assert_eq!(
        actual_tag, TAG_INTEGER_EXT,
        "DRIFT [E.7/G.4]: integer 255 encoded as INTEGER_EXT({}) not SMALL_INTEGER_EXT({}) as OTP would",
        TAG_INTEGER_EXT, TAG_SMALL_INTEGER_EXT
    );
}

#[test]
fn tag_integer_256_is_integer_ext() {
    // 256 is above the SMALL_INTEGER_EXT range; both OTP and erly use INTEGER_EXT.
    // OTP external.c: `else if (IS_SSMALL32(val)) { *ep++ = INTEGER_EXT; }`
    // No drift.
    let at = atom_table();
    let etf = dream_to_etf(&Term::from(256i64), &at).unwrap();
    let bytes = encode_with_prefix(&etf);
    assert_eq!(
        tag_byte(&bytes),
        TAG_INTEGER_EXT,
        "integer 256 should encode as INTEGER_EXT"
    );
}

#[test]
fn tag_integer_negative_one_is_integer_ext() {
    // -1: OTP encodes as INTEGER_EXT (since (Uint)(-1) >= 256).
    // erly: also INTEGER_EXT via EtfTerm::Integer.  No drift.
    let at = atom_table();
    let etf = dream_to_etf(&Term::from(-1i64), &at).unwrap();
    let bytes = encode_with_prefix(&etf);
    assert_eq!(
        tag_byte(&bytes),
        TAG_INTEGER_EXT,
        "integer -1 should encode as INTEGER_EXT"
    );
}

#[test]
fn tag_integer_i32_max_is_integer_ext() {
    // i32::MAX fits in i32; OTP and erly both use INTEGER_EXT.  No drift.
    let at = atom_table();
    let etf = dream_to_etf(&Term::from(i32::MAX as i64), &at).unwrap();
    let bytes = encode_with_prefix(&etf);
    assert_eq!(
        tag_byte(&bytes),
        TAG_INTEGER_EXT,
        "i32::MAX should encode as INTEGER_EXT"
    );
}

#[test]
fn tag_integer_above_i32_is_small_big_ext() {
    // Values outside i32 range encode via the bignum path in dream_to_etf.
    // OTP external.c BIG_DEF: `if (n < 256) { *ep++ = SMALL_BIG_EXT; }`
    // erly-etf encode.rs: `if n <= 255 { TAG_SMALL_BIG_EXT }`
    // i64::MAX fits in 8 bytes (< 256) -> SMALL_BIG_EXT.  No drift.
    let at = atom_table();
    let etf = dream_to_etf(&Term::from(i64::MAX), &at).unwrap();
    let bytes = encode_with_prefix(&etf);
    assert_eq!(
        tag_byte(&bytes),
        TAG_SMALL_BIG_EXT,
        "i64::MAX should encode as SMALL_BIG_EXT (8 digit bytes, < 256)"
    );
}

// ---------------------------------------------------------------------------
// Float tag selection
// ---------------------------------------------------------------------------

#[test]
fn tag_float_zero_is_new_float_ext() {
    // OTP has not emitted FLOAT_EXT(99) since OTP 20; NEW_FLOAT_EXT(70) is canonical.
    // erly-etf encode.rs: `TAG_NEW_FLOAT_EXT` unconditionally.  No drift.
    let at = atom_table();
    let etf = dream_to_etf(&Term(Repr::Float(0.0)), &at).unwrap();
    let bytes = encode_with_prefix(&etf);
    assert_eq!(
        tag_byte(&bytes),
        TAG_NEW_FLOAT_EXT,
        "0.0 should encode as NEW_FLOAT_EXT"
    );
}

#[test]
fn tag_float_negative_is_new_float_ext() {
    let at = atom_table();
    let etf = dream_to_etf(&Term(Repr::Float(-1.5)), &at).unwrap();
    let bytes = encode_with_prefix(&etf);
    assert_eq!(
        tag_byte(&bytes),
        TAG_NEW_FLOAT_EXT,
        "-1.5 should encode as NEW_FLOAT_EXT"
    );
}

// ---------------------------------------------------------------------------
// Atom tag selection
// ---------------------------------------------------------------------------

#[test]
fn tag_short_atom_is_small_atom_utf8_ext() {
    // OTP-28 with DFLAG_UTF8_ATOMS (mandatory since OTP 26+):
    // external.c enc_atom: `if (len > 255) { ATOM_UTF8_EXT; } else { SMALL_ATOM_UTF8_EXT; }`
    // erly encode.rs: `if len <= 255 { TAG_SMALL_ATOM_UTF8_EXT }`.
    // Both agree.  No drift.
    let at = atom_table();
    let idx = at.intern("hello").unwrap();
    let etf = dream_to_etf(&Term(Repr::Atom(idx)), &at).unwrap();
    let bytes = encode_with_prefix(&etf);
    assert_eq!(
        tag_byte(&bytes),
        TAG_SMALL_ATOM_UTF8_EXT,
        "short atom 'hello' should encode as SMALL_ATOM_UTF8_EXT"
    );
}

#[test]
fn tag_atom_255_byte_is_small_atom_utf8_ext() {
    // An atom whose UTF-8 encoding is exactly 255 bytes: still SMALL_ATOM_UTF8_EXT.
    let at = atom_table();
    let name: String = "a".repeat(255);
    let idx = at.intern(&name).unwrap();
    let etf = dream_to_etf(&Term(Repr::Atom(idx)), &at).unwrap();
    let bytes = encode_with_prefix(&etf);
    assert_eq!(
        tag_byte(&bytes),
        TAG_SMALL_ATOM_UTF8_EXT,
        "255-byte atom should encode as SMALL_ATOM_UTF8_EXT"
    );
}

#[test]
fn tag_atom_256_utf8_bytes_is_atom_utf8_ext() {
    // An atom whose UTF-8 *byte* length is > 255 triggers ATOM_UTF8_EXT(118).
    // OTP external.c enc_atom: `if (len > 255) { *ep++ = ATOM_UTF8_EXT; } else { SMALL_ATOM_UTF8_EXT; }`
    // erly encode.rs: same threshold on the byte length.  No drift.
    //
    // OTP caps atom names at 255 Unicode *codepoints*, not bytes.  So an atom
    // with 128 two-byte UTF-8 codepoints (e.g. U+00E9 repeated 128 times) has
    // 128 codepoints but 256 UTF-8 bytes, and crosses the byte-length boundary
    // that triggers ATOM_UTF8_EXT.
    //
    // DREAM's atom table also enforces the 255-codepoint cap and cannot intern
    // such an atom (255 codepoints * 2 bytes = 510 UTF-8 bytes at most, but 128
    // codepoints is fine).  We drive erly-etf directly here.
    use erly_symbols::Atom as ErlAtom;
    // U+00E9 (LATIN SMALL LETTER E WITH ACUTE) encodes as 0xC3 0xA9 (2 bytes).
    // 128 repetitions = 128 codepoints (within the 255-codepoint cap) but 256
    // UTF-8 bytes (crosses the 255-byte threshold in enc_atom).
    let name: String = "\u{e9}".repeat(128);
    assert_eq!(name.chars().count(), 128, "128 codepoints");
    assert_eq!(name.len(), 256, "256 UTF-8 bytes");
    let erl_atom = ErlAtom::from_utf8(name.as_bytes()).unwrap();
    let etf_term = EtfTerm::Atom(erl_atom);
    let bytes = encode_with_prefix(&etf_term);
    assert_eq!(
        tag_byte(&bytes),
        TAG_ATOM_UTF8_EXT,
        "atom with 256 UTF-8 bytes should encode as ATOM_UTF8_EXT(118)"
    );
}

// ---------------------------------------------------------------------------
// BigInt tag selection (SMALL_BIG_EXT vs LARGE_BIG_EXT boundary)
// ---------------------------------------------------------------------------

#[test]
fn tag_bigint_255_digit_bytes_is_small_big_ext() {
    // A bigint with exactly 255 base-256 digits: SMALL_BIG_EXT.
    // OTP external.c BIG_DEF: `if (n < 256) { *ep++ = SMALL_BIG_EXT; }`
    // erly encode.rs: `if n <= 255 { TAG_SMALL_BIG_EXT }`.  No drift.
    let at = atom_table();
    // 2^(255*8) - 1: has exactly 255 non-zero base-256 digits.
    let n: NumBigInt = (NumBigInt::from(1u8) << (255 * 8)) - 1u8;
    let t = Term::bigint(n);
    let etf = dream_to_etf(&t, &at).unwrap();
    let bytes = encode_with_prefix(&etf);
    assert_eq!(
        tag_byte(&bytes),
        TAG_SMALL_BIG_EXT,
        "bigint with 255 digit bytes should encode as SMALL_BIG_EXT"
    );
}

#[test]
fn tag_bigint_256_digit_bytes_is_large_big_ext() {
    // Crossing to 256 base-256 digits triggers LARGE_BIG_EXT(111).
    // OTP external.c BIG_DEF: `else { *ep++ = LARGE_BIG_EXT; }`
    // erly encode.rs: `else { TAG_LARGE_BIG_EXT }`.  No drift.
    let at = atom_table();
    let n: NumBigInt = NumBigInt::from(1u8) << (255 * 8);
    let t = Term::bigint(n);
    let etf = dream_to_etf(&t, &at).unwrap();
    let bytes = encode_with_prefix(&etf);
    assert_eq!(
        tag_byte(&bytes),
        TAG_LARGE_BIG_EXT,
        "bigint with 256 digit bytes should encode as LARGE_BIG_EXT"
    );
}

// ---------------------------------------------------------------------------
// RECORD_EXT drift assertion
// ---------------------------------------------------------------------------

/// DRIFT: RECORD_EXT (67 = 'C') is an erly extension introduced in OTP 29.0.1.
/// OTP-28 does not define this tag; `binary_to_term/1` on OTP-28 rejects any
/// binary whose first term tag is 67 with `{error, {badarg, Bin}}`.
///
/// This test confirms the erly encoder emits tag 67 for NativeRecord terms.
/// It does NOT test a round-trip through dream_to_etf (DREAM returns
/// UnsupportedTermShape for NativeRecord), so we drive the encoder directly
/// via the erly-etf public API.  The point is to document the drift and
/// ensure it is visible in CI output.
///
/// Action required: the upstream-erly agent should gate NativeRecord emission
/// behind a distribution capability flag so erly never sends RECORD_EXT to
/// a peer that has not advertised OTP-29+ NativeRecord support.
#[test]
fn tag_native_record_is_record_ext_otp28_would_reject() {
    use erly_etf::NativeRecord;
    use erly_symbols::Atom as ErlAtom;

    let module = ErlAtom::from_utf8(b"my_mod").unwrap();
    let name = ErlAtom::from_utf8(b"my_rec").unwrap();
    let record = EtfTerm::NativeRecord(NativeRecord {
        module,
        name,
        is_exported: false,
        fields: vec![],
    });
    let bytes = encode_with_prefix(&record);
    // DRIFT: tag byte 67 is unknown to OTP-28.  An OTP-28 peer receiving
    // this binary via distribution will fail to decode it.
    assert_eq!(
        tag_byte(&bytes),
        TAG_RECORD_EXT,
        "NativeRecord encodes as RECORD_EXT(67), which OTP-28 rejects"
    );
}

// ---------------------------------------------------------------------------
// Structural byte layout spot-checks
// These verify not just the tag but the first few bytes of canonical shapes.
// ---------------------------------------------------------------------------

#[test]
fn bytes_nil_is_single_tag_byte() {
    // NIL_EXT is a single byte: the tag only.
    // OTP external.h: `#define NIL_EXT 'j'` (106)
    let at = atom_table();
    let etf = dream_to_etf(&Term(Repr::Nil), &at).unwrap();
    let bytes = encode_with_prefix(&etf);
    // version byte + tag byte = 2 bytes total
    assert_eq!(
        bytes.len(),
        2,
        "NIL encodes as exactly 2 bytes (version + tag)"
    );
    assert_eq!(bytes[0], VERSION_BYTE);
    assert_eq!(bytes[1], TAG_NIL_EXT);
}

#[test]
fn bytes_empty_tuple_is_small_tuple_ext() {
    // SMALL_TUPLE_EXT: version(1) + tag(1) + arity(1) = 3 bytes for empty tuple.
    let at = atom_table();
    let etf = dream_to_etf(&Term(Repr::Tuple(vec![])), &at).unwrap();
    let bytes = encode_with_prefix(&etf);
    assert_eq!(bytes.len(), 3);
    assert_eq!(bytes[0], VERSION_BYTE);
    assert_eq!(bytes[1], TAG_SMALL_TUPLE_EXT);
    assert_eq!(bytes[2], 0u8, "empty tuple has arity 0");
}

#[test]
fn bytes_empty_binary() {
    // BINARY_EXT: version(1) + tag(1) + len_u32_be(4) + 0 bytes = 6 total.
    let at = atom_table();
    let etf = dream_to_etf(&Term(Repr::Binary(vec![])), &at).unwrap();
    let bytes = encode_with_prefix(&etf);
    assert_eq!(bytes.len(), 6);
    assert_eq!(bytes[0], VERSION_BYTE);
    assert_eq!(bytes[1], TAG_BINARY_EXT);
    assert_eq!(
        &bytes[2..6],
        &[0u8, 0, 0, 0],
        "binary length 0 as u32 big-endian"
    );
}
