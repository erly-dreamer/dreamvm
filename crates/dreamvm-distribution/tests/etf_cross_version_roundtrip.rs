//! ETF wire-tag boundaries for selected distribution conversion.
//!
//! Selected owned integer and atom values cross the DREAM to ETF boundary.
//! Other wire shapes use erly ETF terms directly. These checks pin tag bytes
//! against OTP `external.c` and the erly encoder without the retired raw
//! `Term` conversion route.

#![cfg(feature = "term-heap-kernel-migration")]

use dreamvm_distribution::term_conv::owned_to_etf;
use dreamvm_term::OwnedTerm;
use erly_etf::{Term as EtfTerm, encode_with_prefix};
use erly_symbols::Atom;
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

fn selected_small_to_etf(value: i64) -> EtfTerm {
    owned_to_etf(OwnedTerm::portable_small(value).expect("portable immediate"))
        .expect("selected ETF conversion")
}

fn bigint_to_etf(value: NumBigInt) -> EtfTerm {
    let (sign, digits) = value.to_bytes_le();
    EtfTerm::BigInt(erly_etf::BigInt {
        sign: if sign == num_bigint::Sign::Minus {
            erly_etf::Sign::Negative
        } else {
            erly_etf::Sign::Positive
        },
        digits,
    })
}

// ===========================================================================
// Golden tag-byte assertions.
//
// Each test asserts the first byte after the version prefix against OTP's
// canonical wire tag.
// ===========================================================================

/// Extract the term tag byte (byte 1, after the version prefix).
fn tag_byte(bytes: &[u8]) -> u8 {
    assert_eq!(bytes[0], VERSION_BYTE, "missing ETF version byte");
    bytes[1]
}

// ---------------------------------------------------------------------------
// Integer tag selection
// ---------------------------------------------------------------------------

/// Selected owned small integers emit `EtfTerm::SmallInteger` for values
/// in 0..=255, so erly-etf encodes them as
/// SMALL_INTEGER_EXT(97) -- the canonical OTP wire shape (external.c
/// SMALL_DEF: `if ((Uint)val < 256) { *ep++ = SMALL_INTEGER_EXT; }`).
/// Values above 255 (and the rest of sint32) still use INTEGER_EXT(98).
#[test]
fn tag_integer_zero_is_small_integer_ext() {
    let etf = selected_small_to_etf(0i64);
    let bytes = encode_with_prefix(&etf);
    assert_eq!(
        tag_byte(&bytes),
        TAG_SMALL_INTEGER_EXT,
        "integer 0 must encode as canonical SMALL_INTEGER_EXT({}) per OTP-28",
        TAG_SMALL_INTEGER_EXT
    );
}

#[test]
fn tag_integer_255_is_small_integer_ext() {
    let etf = selected_small_to_etf(255i64);
    let bytes = encode_with_prefix(&etf);
    assert_eq!(
        tag_byte(&bytes),
        TAG_SMALL_INTEGER_EXT,
        "integer 255 (upper boundary) must encode as SMALL_INTEGER_EXT({}) per OTP-28",
        TAG_SMALL_INTEGER_EXT
    );
}

#[test]
fn tag_integer_256_is_integer_ext() {
    // 256 is above the SMALL_INTEGER_EXT range; both OTP and erly use INTEGER_EXT.
    // OTP external.c: `else if (IS_SSMALL32(val)) { *ep++ = INTEGER_EXT; }`
    // No drift.
    let etf = selected_small_to_etf(256i64);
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
    let etf = selected_small_to_etf(-1i64);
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
    let etf = selected_small_to_etf(i32::MAX as i64);
    let bytes = encode_with_prefix(&etf);
    assert_eq!(
        tag_byte(&bytes),
        TAG_INTEGER_EXT,
        "i32::MAX should encode as INTEGER_EXT"
    );
}

#[test]
fn tag_integer_above_i32_is_small_big_ext() {
    // Values outside i32 range encode via the bignum wire path.
    // OTP external.c BIG_DEF: `if (n < 256) { *ep++ = SMALL_BIG_EXT; }`
    // erly-etf encode.rs: `if n <= 255 { TAG_SMALL_BIG_EXT }`
    // i64::MAX fits in 8 bytes (< 256) -> SMALL_BIG_EXT.  No drift.
    let etf = bigint_to_etf(NumBigInt::from(i64::MAX));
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
    let etf = EtfTerm::Float(erly_etf::EtfFloat::try_from(0.0).unwrap());
    let bytes = encode_with_prefix(&etf);
    assert_eq!(
        tag_byte(&bytes),
        TAG_NEW_FLOAT_EXT,
        "0.0 should encode as NEW_FLOAT_EXT"
    );
}

#[test]
fn tag_float_negative_is_new_float_ext() {
    let etf = EtfTerm::Float(erly_etf::EtfFloat::try_from(-1.5).unwrap());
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
    let etf = owned_to_etf(OwnedTerm::portable_atom(Atom::from_utf8(b"hello").unwrap()))
        .expect("selected atom conversion");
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
    let name: String = "a".repeat(255);
    let etf = owned_to_etf(OwnedTerm::portable_atom(
        Atom::from_utf8(name.as_bytes()).unwrap(),
    ))
    .expect("selected atom conversion");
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
    // 2^(255*8) - 1: has exactly 255 non-zero base-256 digits.
    let n: NumBigInt = (NumBigInt::from(1u8) << (255 * 8)) - 1u8;
    let etf = bigint_to_etf(n);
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
    let n: NumBigInt = NumBigInt::from(1u8) << (255 * 8);
    let etf = bigint_to_etf(n);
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
/// It drives the encoder directly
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
    let record = EtfTerm::native_record(NativeRecord {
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
    let etf = EtfTerm::Nil;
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
    let etf = EtfTerm::Tuple(Vec::new());
    let bytes = encode_with_prefix(&etf);
    assert_eq!(bytes.len(), 3);
    assert_eq!(bytes[0], VERSION_BYTE);
    assert_eq!(bytes[1], TAG_SMALL_TUPLE_EXT);
    assert_eq!(bytes[2], 0u8, "empty tuple has arity 0");
}

#[test]
fn bytes_empty_binary() {
    // BINARY_EXT: version(1) + tag(1) + len_u32_be(4) + 0 bytes = 6 total.
    let etf = EtfTerm::Binary(Vec::new());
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
