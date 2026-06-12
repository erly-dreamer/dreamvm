//! BER TLV codec -- `decode_ber_tlv` and `encode_ber_tlv`.
//!
//! ## OTP term shape contract
//!
//! This module produces and consumes the exact term shape that OTP's
//! `asn1rt_nif` NIF uses, transcribed from
//! `lib/asn1/c_src/asn1_erl_nif.c` (OTP 29.0.1).
//!
//! ### Tag encoding (decode output / encode input)
//!
//! OTP packs the ASN.1 class bits and tag number into a single unsigned
//! integer. For a one-byte tag (tag number 0..30):
//!
//! ```text
//!   tag_uint = ((byte & 0xC0) << 10) | (byte & 0x1F)
//! ```
//!
//! Class bits 7-6 of the first byte shift left 10 to sit at positions 17-16
//! of the uint. Tag-number bits 4-0 fill the lower 5 bits. The
//! constructed/primitive form bit (byte bit 5) is NOT stored in the tag uint;
//! it governs whether the value term is a list (constructed) or binary
//! (primitive).
//!
//! OTP source: `ber_decode_tag`, lines 895-939.
//!
//! ### Value encoding (decode output / encode input)
//!
//! - **Primitive** element: `Value` is `Repr::Binary`.
//! - **Constructed** element: `Value` is a proper Erlang list (`Repr::Cons` /
//!   `Repr::Nil`) of nested `{TagUint, Value}` tuples.
//!
//! ### `decode_ber_tlv/1` return
//!
//! Returns `{TLV, RestBinary}` where `TLV = {TagUint, Value}`.
//! OTP source: `ber_decode_begin`, lines 841-861.
//!
//! On error, OTP's `decode_ber_tlv_raw` NIF returns `{error, {Reason, Pos}}`
//! (`make_ber_error_term`, lines 1233-1257), and the Erlang wrapper
//! `decode_ber_tlv/1` (`asn1rt_nif.erl:97-103`) re-raises it as
//! `exit({error, {asn1, {Reason, Pos}}})`. `Reason` is one of `invalid_tag`,
//! `invalid_length`, `invalid_value`; `Pos` is the byte offset of the cursor
//! when the error was detected.
//!
//! ### `encode_ber_tlv/1` input
//!
//! Takes a single `{TagUint, Value}` term.
//! OTP source: `encode_ber_tlv` (NIF, lines 1276-1318) and `ber_encode`
//! (lines 1027-1099). The exported `asn1rt_nif:encode_ber_tlv/1` IS the NIF
//! (see the `-nifs` attribute), so on malformed input it returns `{error, -1}`
//! as a normal value, NOT an exception.

use dreamvm_error::Exception;
use dreamvm_term::{Repr, Term};

use crate::iolist::flatten_iolist;

// ---------------------------------------------------------------------------
// Decode error model
//
// OTP threads a single integer error code (`ASN1_*_ERROR`) plus the cursor
// position (`ib_index`) up the call stack. `make_ber_error_term` maps the
// code to a reason atom and pairs it with the position. DREAM mirrors this:
// `DecodeError` carries the reason atom name and the byte position, and the
// public entry point builds the final exit term.
//
// OTP source: error codes lines 33-37; `make_ber_error_term` lines 1233-1257;
// Erlang wrapper `asn1rt_nif.erl:97-103`.
// ---------------------------------------------------------------------------

/// A BER decode error: the OTP reason atom plus the byte position.
struct DecodeError {
    reason: &'static str,
    pos: usize,
}

impl DecodeError {
    fn tag(pos: usize) -> Self {
        DecodeError {
            reason: "invalid_tag",
            pos,
        }
    }
    fn length(pos: usize) -> Self {
        DecodeError {
            reason: "invalid_length",
            pos,
        }
    }
    fn value(pos: usize) -> Self {
        DecodeError {
            reason: "invalid_value",
            pos,
        }
    }
    /// The recursion-bound hit. OTP returns a bare `ASN1_ERROR` (-1) from the
    /// stack-depth guard, which `make_ber_error_term` maps to the `unknown`
    /// reason (the `default:` arm). OTP source: `ber_decode_value` lines
    /// 954-958, `make_ber_error_term` lines 1251-1253.
    fn unknown(pos: usize) -> Self {
        DecodeError {
            reason: "unknown",
            pos,
        }
    }
}

/// Build the `exit({error, {asn1, {Reason, Pos}}})` exception OTP raises.
///
/// OTP source: `make_ber_error_term` (lines 1233-1257) producing
/// `{error, {Reason, Pos}}`, then the Erlang wrapper `decode_ber_tlv/1`
/// (`asn1rt_nif.erl:100`) wrapping it as `exit({error, {asn1, {Reason, Pos}}})`.
fn decode_exit(err: DecodeError) -> Exception {
    let reason_atom = Term::atom(err.reason.parse().expect("static atom literal"));
    let pos_int = Term(Repr::Int(err.pos as i64));
    let reason_pos = Term(Repr::Tuple(Box::new(vec![reason_atom, pos_int])));
    let asn1_atom = Term::atom("asn1".parse().expect("static atom literal"));
    let inner = Term(Repr::Tuple(Box::new(vec![asn1_atom, reason_pos])));
    let error_atom = Term::atom("error".parse().expect("static atom literal"));
    let outer = Term(Repr::Tuple(Box::new(vec![error_atom, inner])));
    Exception::exit(outer)
}

// ---------------------------------------------------------------------------
// Tag decode
// ---------------------------------------------------------------------------

/// Decode the BER tag field, advancing `ib_index`. Returns `(tag_uint, form)`
/// where `form` is `true` for constructed.
///
/// OTP source: `ber_decode_tag`, lines 895-939.
fn decode_tag(buf: &[u8], ib_index: &mut usize) -> Result<(u32, bool), DecodeError> {
    let first = buf[*ib_index];
    let class_bits = (first & 0xC0) as u32;
    let constructed = (first & 0x20) != 0;
    let tag_num_raw = (first & 0x1F) as u32;

    if tag_num_raw < 31 {
        // Short form. OTP lines 905-907.
        let tag_uint = (class_bits << 10) | tag_num_raw;
        *ib_index += 1;
        Ok((tag_uint, constructed))
    } else {
        // Long form. OTP lines 908-937: needs at least 3 bytes total.
        if *ib_index + 3 > buf.len() {
            return Err(DecodeError::value(*ib_index));
        }
        *ib_index += 1;
        let mut tag_no: u32 = class_bits << 10;
        // First continuation byte: high bit signals a second continuation.
        // OTP lines 926-929.
        let tmp = buf[*ib_index] as u32;
        if tmp >= 128 {
            tag_no |= (tmp & 0x7F) << 7;
            *ib_index += 1;
        }
        // Final continuation byte: high bit must be clear. OTP lines 930-935.
        let tmp = buf[*ib_index] as u32;
        if tmp >= 128 {
            return Err(DecodeError::tag(*ib_index)); // tag number > 16K
        }
        tag_no |= tmp;
        *ib_index += 1;
        Ok((tag_no, constructed))
    }
}

// ---------------------------------------------------------------------------
// Value decode
// ---------------------------------------------------------------------------

/// Decode the BER length + value fields, advancing `ib_index`. `depth` bounds
/// recursion (OTP uses an 8192-pointer-word stack heuristic, lines 954-958).
///
/// OTP source: `ber_decode_value`, lines 946-1018.
fn decode_value(
    buf: &[u8],
    ib_index: &mut usize,
    constructed: bool,
    depth: usize,
    buf_len: usize,
) -> Result<Term, DecodeError> {
    // Recursion bound. OTP guards against deep nesting with a C-stack-distance
    // heuristic (`abs((char*)value - (char*)ib_index) >= sizeof(void*) * 8192`,
    // lines 954-958) and returns a bare ASN1_ERROR (-1), which
    // `make_ber_error_term` maps to the `unknown` reason. The exact firing
    // depth and the reported byte position are a function of OTP's C
    // stack-frame size for `ber_decode_value` -- implementation-defined, not
    // part of the BER contract, and not portably reproducible. DREAM uses a
    // flat depth cap (well beyond any real DER structure) and matches OTP's
    // reproducible behaviour: the `unknown` reason atom. The reported position
    // is DREAM's cursor, not OTP's stack-derived value.
    if depth > 1024 {
        return Err(DecodeError::unknown(*ib_index));
    }

    let len_byte = buf[*ib_index];

    if len_byte & 0x80 == 0 {
        // Short definite length. OTP lines 960-961, 993-995.
        let len = len_byte as usize;
        // OTP line 993: len > buf_len - (ib_index + 1) -> VALUE_ERROR, BEFORE
        // advancing past the length byte.
        if len > buf_len.saturating_sub(*ib_index + 1) {
            return Err(DecodeError::value(*ib_index));
        }
        *ib_index += 1;
        decode_definite(buf, ib_index, constructed, len, depth, buf_len)
    } else if len_byte == 0x80 {
        // Indefinite length. OTP lines 962-980.
        *ib_index += 1;
        // OTP line 965: ib_index+1 >= buf_len OR primitive -> INDEF_LEN_ERROR.
        if *ib_index + 1 >= buf_len || !constructed {
            return Err(DecodeError::length(*ib_index));
        }
        let mut items: Vec<Term> = Vec::new();
        // OTP line 968: loop while not (buf[i]==0 && buf[i+1]==0).
        while !(buf[*ib_index] == 0 && buf[*ib_index + 1] == 0) {
            let tlv = decode_tlv(buf, ib_index, depth + 1, buf_len)?;
            items.push(tlv);
            // OTP line 974.
            if *ib_index + 1 >= buf_len {
                return Err(DecodeError::length(*ib_index));
            }
        }
        *ib_index += 2; // skip 0x00 0x00 end-of-contents
        Ok(vec_to_list(items))
    } else {
        // Long definite length. OTP lines 981-995.
        let lenoflen = (len_byte & 0x7F) as usize;
        // OTP line 983: lenoflen > buf_len - (ib_index + 1) -> LEN_ERROR.
        if lenoflen > buf_len.saturating_sub(*ib_index + 1) {
            return Err(DecodeError::length(*ib_index));
        }
        // OTP lines 986-991: read lenoflen bytes, advancing ib_index first.
        // The overflow guard `len < (1 << 24)` (OTP's `sizeof(len)-1` quirk,
        // line 988) is reproduced exactly for byte-position fidelity.
        let mut len: u32 = 0;
        for _ in 0..lenoflen {
            *ib_index += 1;
            if len >= (1u32 << 24) {
                return Err(DecodeError::length(*ib_index));
            }
            len = (len << 8) + buf[*ib_index] as u32;
        }
        let len = len as usize;
        // OTP line 993: same value-length check.
        if len > buf_len.saturating_sub(*ib_index + 1) {
            return Err(DecodeError::value(*ib_index));
        }
        *ib_index += 1;
        decode_definite(buf, ib_index, constructed, len, depth, buf_len)
    }
}

/// Decode a definite-length value. The caller has already performed OTP's
/// value-length check (line 993) and advanced past the length byte.
/// OTP source: `ber_decode_value` definite-length tail, lines 996-1016.
fn decode_definite(
    buf: &[u8],
    ib_index: &mut usize,
    constructed: bool,
    len: usize,
    depth: usize,
    buf_len: usize,
) -> Result<Term, DecodeError> {
    if constructed {
        // OTP lines 996-1009.
        let end_index = *ib_index + len;
        if end_index > buf_len {
            return Err(DecodeError::length(*ib_index));
        }
        let mut items: Vec<Term> = Vec::new();
        while *ib_index < end_index {
            // OTP passes `end_index` as the buffer bound for children.
            let tlv = decode_tlv(buf, ib_index, depth + 1, end_index)?;
            items.push(tlv);
        }
        Ok(vec_to_list(items))
    } else {
        // OTP lines 1010-1016.
        if *ib_index + len > buf_len {
            return Err(DecodeError::length(*ib_index));
        }
        let bytes = buf[*ib_index..*ib_index + len].to_vec();
        *ib_index += len;
        Ok(Term(Repr::Binary(Box::new(bytes))))
    }
}

/// Decode one TLV element, advancing `ib_index`. `buf_len` is the active
/// buffer bound (the whole input, or a constructed value's `end_index`).
///
/// OTP source: `ber_decode`, lines 863-889.
fn decode_tlv(
    buf: &[u8],
    ib_index: &mut usize,
    depth: usize,
    buf_len: usize,
) -> Result<Term, DecodeError> {
    // OTP line 870: buffer must hold at least two bytes.
    if *ib_index + 2 > buf_len {
        return Err(DecodeError::value(*ib_index));
    }
    let (tag_uint, constructed) = decode_tag(buf, ib_index)?;
    // OTP line 877: after the tag, at least one length byte must remain.
    if *ib_index >= buf_len {
        return Err(DecodeError::tag(*ib_index));
    }
    let value = decode_value(buf, ib_index, constructed, depth, buf_len)?;
    let tag_term = Term(Repr::Int(tag_uint as i64));
    Ok(Term(Repr::Tuple(Box::new(vec![tag_term, value]))))
}

// ---------------------------------------------------------------------------
// Public decode entrypoint
// ---------------------------------------------------------------------------

/// BIF implementation: `asn1rt_nif:decode_ber_tlv/1`.
///
/// Decodes one BER TLV from the head of `bin_term`, returns `{TLV, Rest}`.
/// Accepts any `iolist()`/`binary()` (OTP uses `enif_inspect_iolist_as_binary`,
/// line 1265). On a malformed TLV, raises `exit({error, {asn1, {Reason, Pos}}})`.
///
/// OTP source: `decode_ber_tlv_raw` (NIF, lines 1259-1274) wrapped by
/// `decode_ber_tlv/1` (`asn1rt_nif.erl:97-103`).
#[dreamvm_bif_macro::bif(module = "asn1rt_nif", name = "decode_ber_tlv", arity = 1, cost = 10)]
pub fn decode_ber_tlv(bin_term: Term) -> Result<Term, Exception> {
    let bytes = match flatten_iolist(&bin_term) {
        Some(b) => b,
        // OTP: enif_inspect_iolist_as_binary false -> badarg (line 1266).
        None => return Err(Exception::badarg_no_interner()),
    };
    let buf = bytes.as_slice();
    let buf_len = buf.len();
    let mut ib_index: usize = 0;
    match decode_tlv(buf, &mut ib_index, 0, buf_len) {
        Ok(tlv) => {
            let rest = buf[ib_index..].to_vec();
            Ok(Term(Repr::Tuple(Box::new(vec![
                tlv,
                Term(Repr::Binary(Box::new(rest))),
            ]))))
        }
        Err(e) => Err(decode_exit(e)),
    }
}

// ---------------------------------------------------------------------------
// Encode
// ---------------------------------------------------------------------------

/// BIF implementation: `asn1rt_nif:encode_ber_tlv/1`.
///
/// Encodes a `{TagUint, Value}` TLV term to a binary, or returns `{error, -1}`
/// on malformed input.
///
/// OTP source: `encode_ber_tlv` (NIF lines 1276-1318) and `ber_encode`
/// (lines 1027-1099). The NIF returns `{error, EncodeErr}` where `EncodeErr`
/// is `ASN1_ERROR` (-1) on any structural failure; the exported function is
/// the NIF itself, so this is a normal return value, not an exception.
#[dreamvm_bif_macro::bif(module = "asn1rt_nif", name = "encode_ber_tlv", arity = 1, cost = 10)]
pub fn encode_ber_tlv(tlv_term: Term) -> Result<Term, Exception> {
    let mut out: Vec<u8> = Vec::with_capacity(64);
    match encode_tlv_into(&tlv_term, &mut out) {
        Ok(()) => Ok(Term(Repr::Binary(Box::new(out)))),
        Err(()) => Ok(encode_error_tuple()),
    }
}

/// Build the `{error, -1}` tuple the encode NIF returns on failure.
///
/// OTP source: lines 1291-1293, 1315-1317 (`enif_make_int(env, encode_err)`
/// where `encode_err == ASN1_ERROR == -1`).
fn encode_error_tuple() -> Term {
    let error_atom = Term::atom("error".parse().expect("static atom literal"));
    Term(Repr::Tuple(Box::new(vec![error_atom, Term(Repr::Int(-1))])))
}

/// Encode one `{TagUint, Value}` TLV recursively into `out`. Returns `Err(())`
/// (= `ASN1_ERROR`) on malformed input.
///
/// OTP source: `ber_encode`, lines 1027-1099.
fn encode_tlv_into(tlv: &Term, out: &mut Vec<u8>) -> Result<(), ()> {
    let (tag_term, value_term) = match &tlv.0 {
        Repr::Tuple(elems) if elems.len() == 2 => (&elems[0], &elems[1]),
        _ => return Err(()),
    };
    // OTP's `ber_encode_tag` reads the tag with `enif_get_uint`, which
    // rejects any term that does not fit an `unsigned int` (0..=u32::MAX).
    // A negative tag, or one above u32::MAX, returns ASN1_ERROR -> {error,-1}.
    // OTP source: `ber_encode_tag`, lines 1102-1106.
    let tag_uint = match &tag_term.0 {
        Repr::Int(n) if (0..=u32::MAX as i64).contains(n) => *n as u32,
        _ => return Err(()),
    };

    // Encode value to a scratch buffer so we know the content length.
    let mut content: Vec<u8> = Vec::new();
    let form: u8 = match &value_term.0 {
        Repr::Binary(bytes) => {
            content.extend_from_slice(bytes);
            0 // ASN1_PRIMITIVE = 0
        }
        Repr::Nil => {
            // Constructed, empty list. OTP lines 1063-1067.
            0x20 // ASN1_CONSTRUCTED = 0x20
        }
        Repr::Cons(_) => {
            // Constructed: encode children. OTP lines 1055-1088.
            for child in iter_list(value_term)? {
                encode_tlv_into(&child, &mut content)?;
            }
            0x20
        }
        _ => return Err(()),
    };

    // Encode tag. OTP source: `ber_encode_tag`, lines 1102-1135.
    //   head_tag = form | ((class_tag_no & 0x30000) >> 10)
    //   tag_num  = class_tag_no & 0xFFFF
    let class_bits = ((tag_uint & 0x3_0000) >> 10) as u8;
    let tag_num = tag_uint & 0xFFFF;
    let head_byte = form | class_bits;

    if tag_num <= 30 {
        out.push(head_byte | (tag_num as u8));
    } else {
        // Long-form tag. OTP lines 1116-1133.
        out.push(head_byte | 0x1F);
        let mut tmp = tag_num;
        let mut segs: Vec<u8> = Vec::new();
        segs.push((tmp & 0x7F) as u8); // last segment: no continuation bit
        tmp >>= 7;
        while tmp > 0 {
            segs.push(((tmp & 0x7F) | 0x80) as u8); // continuation bit set
            tmp >>= 7;
        }
        segs.reverse(); // MSB first
        out.extend_from_slice(&segs);
    }

    // Encode length. OTP source: `ber_encode_length`, lines 1137-1163.
    encode_length(content.len(), out);

    // Append content.
    out.extend_from_slice(&content);
    Ok(())
}

/// Encode a BER length field.
///
/// OTP source: `ber_encode_length`, lines 1137-1163.
fn encode_length(len: usize, out: &mut Vec<u8>) {
    if len < 128 {
        out.push(len as u8);
    } else {
        let mut tmp = len;
        let mut bytes: Vec<u8> = Vec::new();
        while tmp > 0 {
            bytes.push((tmp & 0xFF) as u8);
            tmp >>= 8;
        }
        out.push(bytes.len() as u8 | 0x80); // length-of-length byte
        bytes.reverse(); // MSB first
        out.extend_from_slice(&bytes);
    }
}

// ---------------------------------------------------------------------------
// List helpers
// ---------------------------------------------------------------------------

/// Collect a proper Erlang list term into a `Vec<Term>`. Returns `Err(())` on
/// an improper list (malformed encode input -> `ASN1_ERROR`).
fn iter_list(list: &Term) -> Result<Vec<Term>, ()> {
    let mut result = Vec::new();
    let mut node = list;
    loop {
        match &node.0 {
            Repr::Nil => break,
            Repr::Cons(cell) => {
                result.push(cell.0.clone());
                node = &cell.1;
            }
            _ => return Err(()),
        }
    }
    Ok(result)
}

/// Build a proper Erlang list from a `Vec<Term>`.
fn vec_to_list(items: Vec<Term>) -> Term {
    let mut list = Term(Repr::Nil);
    for item in items.into_iter().rev() {
        list = Term(Repr::Cons(Box::new((item, list))));
    }
    list
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    // -----------------------------------------------------------------------
    // DER test vectors
    //
    // All decode/roundtrip vectors are verified against OTP 29.0.1
    // `asn1rt_nif:decode_ber_tlv/1` and `asn1rt_nif:encode_ber_tlv/1` and
    // committed to the oracle TOML. See `tests/oracles/asn1_ber_oracle.toml`.
    // -----------------------------------------------------------------------

    /// Helper: extract `{Tag, Value, Rest}` from a `{TLV, Rest}` decode result.
    fn unwrap_decode(result: Term) -> (Term, Term, Term) {
        let outer = match result.into_repr() {
            Repr::Tuple(e) => e,
            _ => panic!("expected outer {{TLV, Rest}} tuple"),
        };
        assert_eq!(outer.len(), 2);
        let tlv_elems = match outer[0].0 {
            Repr::Tuple(ref e) => e.clone(),
            _ => panic!("expected {{Tag, Value}} TLV"),
        };
        assert_eq!(tlv_elems.len(), 2);
        (tlv_elems[0].clone(), tlv_elems[1].clone(), outer[1].clone())
    }

    /// UNIVERSAL PRIMITIVE INTEGER zero.
    /// OTP: `decode_ber_tlv_inner(<<2,1,0>>)` -> `{{2,<<0>>},<<>>}`.
    #[test]
    fn decode_integer_zero() {
        let input = Term(Repr::Binary(Box::new(vec![0x02, 0x01, 0x00])));
        let result = decode_ber_tlv_inner(input).expect("decode INTEGER zero");
        let (tag, value, rest) = unwrap_decode(result);
        assert_eq!(tag, Term(Repr::Int(2)), "UNIVERSAL INTEGER tag = 2");
        assert!(matches!(value.0, Repr::Binary(ref b) if b.as_slice() == [0x00u8]));
        assert!(matches!(rest.0, Repr::Binary(ref b) if b.is_empty()));
    }

    /// UNIVERSAL CONSTRUCTED SEQUENCE containing two INTEGERs.
    /// OTP: `decode_ber_tlv_inner(<<48,6,2,1,1,2,1,2>>)` -> `{{16,[{2,<<1>>},{2,<<2>>}]},<<>>}`.
    #[test]
    fn decode_sequence_two_ints() {
        let input = Term(Repr::Binary(Box::new(vec![
            0x30, 0x06, 0x02, 0x01, 0x01, 0x02, 0x01, 0x02,
        ])));
        let result = decode_ber_tlv_inner(input).expect("decode SEQUENCE");
        let (tag, value, rest) = unwrap_decode(result);
        assert_eq!(tag, Term(Repr::Int(16)), "SEQUENCE tag = 16");
        assert!(matches!(rest.0, Repr::Binary(ref b) if b.is_empty()));
        let children = iter_list(&value).expect("value must be a list");
        assert_eq!(children.len(), 2);
    }

    /// iolist input is accepted (F-0007).
    /// OTP: `decode_ber_tlv_inner([2,1,[0]])` -> `{{2,<<0>>},<<>>}`.
    #[test]
    fn decode_accepts_iolist() {
        // Build [2, 1, [0]] -- a nested iolist equivalent to <<2,1,0>>.
        let inner = cons(Term(Repr::Int(0)), Term(Repr::Nil)); // [0]
        let list = cons(
            Term(Repr::Int(2)),
            cons(Term(Repr::Int(1)), cons(inner, Term(Repr::Nil))),
        );
        let result = decode_ber_tlv_inner(list).expect("decode iolist");
        let (tag, value, _) = unwrap_decode(result);
        assert_eq!(tag, Term(Repr::Int(2)));
        assert!(matches!(value.0, Repr::Binary(ref b) if b.as_slice() == [0x00u8]));
    }

    fn cons(head: Term, tail: Term) -> Term {
        Term(Repr::Cons(Box::new((head, tail))))
    }

    /// Roundtrip: decode then re-encode must be byte-equal.
    #[test]
    fn roundtrip_sequence_large_int() {
        let original: Vec<u8> = vec![0x30, 0x05, 0x02, 0x03, 0x00, 0xFF, 0xE1];
        let decoded = decode_ber_tlv_inner(Term(Repr::Binary(Box::new(original.clone()))))
            .expect("decode for roundtrip");
        let tlv = match decoded.0 {
            Repr::Tuple(ref e) => e[0].clone(),
            _ => panic!("expected {{TLV, Rest}}"),
        };
        let re_encoded = encode_ber_tlv_inner(tlv).expect("encode for roundtrip");
        assert!(matches!(re_encoded.0, Repr::Binary(ref b) if b.as_slice() == original.as_slice()));
    }

    /// Trailing bytes are returned as the rest binary.
    #[test]
    fn decode_with_trailing_bytes() {
        let input = Term(Repr::Binary(Box::new(vec![0x02, 0x01, 0x07, 0xDE, 0xAD])));
        let result = decode_ber_tlv_inner(input).expect("decode with trailing");
        let (_, _, rest) = unwrap_decode(result);
        assert!(matches!(rest.0, Repr::Binary(ref b) if b.as_slice() == [0xDEu8, 0xAD]));
    }

    /// Truncated input returns the OTP exit shape with position (F-0005).
    /// OTP: `decode_ber_tlv_inner(<<2>>)` -> `exit({error,{asn1,{invalid_value,0}}})`.
    #[test]
    fn decode_truncated_carries_position() {
        let input = Term(Repr::Binary(Box::new(vec![0x02])));
        let err = decode_ber_tlv_inner(input).expect_err("truncated must error");
        let reason = exit_reason(&err);
        // {error, {asn1, {invalid_value, 0}}}
        assert_error_asn1_reason_pos(&reason, "invalid_value", 0);
    }

    /// Length-overrun error reports the position of the length byte (F-0005).
    /// OTP: `decode_ber_tlv_inner(<<2,5,0>>)` -> `exit({error,{asn1,{invalid_value,1}}})`.
    #[test]
    fn decode_length_overrun_position() {
        let input = Term(Repr::Binary(Box::new(vec![0x02, 0x05, 0x00])));
        let err = decode_ber_tlv_inner(input).expect_err("length overrun must error");
        let reason = exit_reason(&err);
        assert_error_asn1_reason_pos(&reason, "invalid_value", 1);
    }

    /// Indefinite-length on a primitive errors with invalid_length at pos 2.
    /// OTP: `decode_ber_tlv_inner(<<2,16#80,0,0>>)` -> `exit({error,{asn1,{invalid_length,2}}})`.
    #[test]
    fn decode_indefinite_primitive_position() {
        let input = Term(Repr::Binary(Box::new(vec![0x02, 0x80, 0x00, 0x00])));
        let err = decode_ber_tlv_inner(input).expect_err("indefinite primitive must error");
        let reason = exit_reason(&err);
        assert_error_asn1_reason_pos(&reason, "invalid_length", 2);
    }

    /// Bad long-form tag errors with invalid_tag at pos 2.
    /// OTP: `decode_ber_tlv_inner(<<16#1F,16#FF,16#FF,16#FF>>)` ->
    ///   `exit({error,{asn1,{invalid_tag,2}}})`.
    #[test]
    fn decode_bad_long_tag_position() {
        let input = Term(Repr::Binary(Box::new(vec![0x1F, 0xFF, 0xFF, 0xFF])));
        let err = decode_ber_tlv_inner(input).expect_err("bad long tag must error");
        let reason = exit_reason(&err);
        assert_error_asn1_reason_pos(&reason, "invalid_tag", 2);
    }

    /// Long length-of-length overflow reports invalid_length at pos 6.
    /// OTP: `decode_ber_tlv_inner(<<2,16#88,255,255,255,255,255,255,255,255>>)` ->
    ///   `exit({error,{asn1,{invalid_length,6}}})`.
    #[test]
    fn decode_lenoflen_overflow_position() {
        let input = Term(Repr::Binary(Box::new(vec![
            0x02, 0x88, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF,
        ])));
        let err = decode_ber_tlv_inner(input).expect_err("lenoflen overflow must error");
        let reason = exit_reason(&err);
        assert_error_asn1_reason_pos(&reason, "invalid_length", 6);
    }

    /// Recursion-bound nesting maps to OTP's `unknown` reason atom.
    ///
    /// OTP's stack-depth guard returns a bare `ASN1_ERROR` (-1), which
    /// `make_ber_error_term` maps to `unknown`. Observed against OTP 29.0.1:
    /// 2048 nested `<<16#A0,16#80,...>>` indefinite wrappers yield
    /// `exit({error,{asn1,{unknown,_Pos}}})`. The byte position is
    /// implementation-defined (OTP's stack layout), so this only pins the
    /// reason atom, not the position.
    #[test]
    fn decode_deep_nesting_uses_unknown_reason() {
        // 2048 nested indefinite-length constructed wrappers, never terminated.
        let mut bytes = Vec::with_capacity(4096);
        for _ in 0..2048 {
            bytes.insert(0, 0x80);
            bytes.insert(0, 0xA0);
        }
        let err = decode_ber_tlv_inner(Term(Repr::Binary(Box::new(bytes))))
            .expect_err("deep nesting must error");
        let reason = exit_reason(&err);
        // {error, {asn1, {unknown, Pos}}}
        let outer = match &reason.0 {
            Repr::Tuple(e) if e.len() == 2 => e,
            other => panic!("expected {{error, _}}, got {other:?}"),
        };
        assert_eq!(outer[0], Term::atom("error".parse().unwrap()));
        let asn1_tuple = match &outer[1].0 {
            Repr::Tuple(e) if e.len() == 2 => e,
            other => panic!("expected {{asn1, _}}, got {other:?}"),
        };
        assert_eq!(asn1_tuple[0], Term::atom("asn1".parse().unwrap()));
        let reason_pos = match &asn1_tuple[1].0 {
            Repr::Tuple(e) if e.len() == 2 => e,
            other => panic!("expected {{Reason, Pos}}, got {other:?}"),
        };
        assert_eq!(
            reason_pos[0],
            Term::atom("unknown".parse().unwrap()),
            "recursion-bound reason must be `unknown`, matching OTP"
        );
    }

    /// A tag integer above `u32::MAX` is rejected with `{error, -1}`, matching
    /// OTP's `enif_get_uint` in `ber_encode_tag`.
    ///
    /// OTP 29.0.1: `encode_ber_tlv({4294967296, <<>>})` -> `{error,-1}`;
    /// `encode_ber_tlv({4294967295, <<>>})` -> `<<223,131,255,127,0>>`.
    #[test]
    fn encode_oversized_tag_returns_error_tuple() {
        // 2^32 is one past u32::MAX -> OTP rejects.
        let tlv = Term(Repr::Tuple(Box::new(vec![
            Term(Repr::Int(4_294_967_296)),
            Term(Repr::Binary(Box::default())),
        ])));
        let result = encode_ber_tlv_inner(tlv).expect("encode must return a value");
        match result.into_repr() {
            Repr::Tuple(ref e) if e.len() == 2 => {
                assert_eq!(e[0], Term::atom("error".parse().unwrap()));
                assert_eq!(e[1], Term(Repr::Int(-1)));
            }
            other => panic!("expected {{error, -1}} for oversized tag, got {other:?}"),
        }
    }

    /// The maximum `u32` tag (`4294967295`) still encodes; the boundary is
    /// exact. OTP 29.0.1: `encode_ber_tlv({4294967295, <<>>})` ->
    /// `<<223,131,255,127,0>>`.
    #[test]
    fn encode_max_u32_tag_succeeds() {
        let tlv = Term(Repr::Tuple(Box::new(vec![
            Term(Repr::Int(4_294_967_295)),
            Term(Repr::Binary(Box::default())),
        ])));
        let result = encode_ber_tlv_inner(tlv).expect("encode must succeed at u32::MAX tag");
        match &result.0 {
            Repr::Binary(b) => assert_eq!(b.as_slice(), [223, 131, 255, 127, 0]),
            other => panic!("expected binary, got {other:?}"),
        }
    }

    /// `encode_ber_tlv` on malformed input returns `{error, -1}`, not an
    /// exception (F-0006).
    /// OTP: `encode_ber_tlv_inner(foo)` -> `{error,-1}` (a value).
    #[test]
    fn encode_invalid_returns_error_tuple() {
        let result = encode_ber_tlv_inner(Term::atom("foo".parse().expect("static atom")))
            .expect("encode must return a value, not raise");
        match result.into_repr() {
            Repr::Tuple(ref e) if e.len() == 2 => {
                assert_eq!(e[0], Term::atom("error".parse().unwrap()));
                assert_eq!(e[1], Term(Repr::Int(-1)));
            }
            other => panic!("expected {{error, -1}}, got {other:?}"),
        }
    }

    /// `encode_ber_tlv_inner({2, 1})` (value is a bare int, not binary/list) also
    /// returns `{error, -1}`.
    /// OTP: `encode_ber_tlv_inner({2,1})` -> `{error,-1}`.
    #[test]
    fn encode_bad_value_returns_error_tuple() {
        let tlv = Term(Repr::Tuple(Box::new(vec![
            Term(Repr::Int(2)),
            Term(Repr::Int(1)),
        ])));
        let result = encode_ber_tlv_inner(tlv).expect("encode must return a value");
        match result.into_repr() {
            Repr::Tuple(ref e) if e.len() == 2 => {
                assert_eq!(e[1], Term(Repr::Int(-1)));
            }
            other => panic!("expected {{error, -1}}, got {other:?}"),
        }
    }

    // --- exit-term inspection helpers ------------------------------------

    /// Extract the reason term from an exit exception.
    fn exit_reason(exc: &Exception) -> Term {
        exc.value.clone()
    }

    /// Assert the reason is `{error, {asn1, {ReasonAtom, Pos}}}`.
    fn assert_error_asn1_reason_pos(reason: &Term, expected_reason: &str, expected_pos: i64) {
        let outer = match &reason.0 {
            Repr::Tuple(e) if e.len() == 2 => e,
            other => panic!("expected {{error, _}}, got {other:?}"),
        };
        assert_eq!(outer[0], Term::atom("error".parse().unwrap()));
        let asn1_tuple = match &outer[1].0 {
            Repr::Tuple(e) if e.len() == 2 => e,
            other => panic!("expected {{asn1, _}}, got {other:?}"),
        };
        assert_eq!(asn1_tuple[0], Term::atom("asn1".parse().unwrap()));
        let reason_pos = match &asn1_tuple[1].0 {
            Repr::Tuple(e) if e.len() == 2 => e,
            other => panic!("expected {{Reason, Pos}}, got {other:?}"),
        };
        assert_eq!(
            reason_pos[0],
            Term::atom(expected_reason.parse().unwrap()),
            "reason atom mismatch"
        );
        assert_eq!(
            reason_pos[1],
            Term(Repr::Int(expected_pos)),
            "error position mismatch"
        );
    }
}
