//! BER TLV codec -- `decode_ber_tlv` and `encode_ber_tlv`.
//!
//! ## OTP term shape contract
//!
//! This module produces and consumes the exact term shape that OTP's
//! `asn1rt_nif` NIF uses, transcribed from
//! `lib/asn1/c_src/asn1_erl_nif.c` (OTP 28.3).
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
//! ### `encode_ber_tlv/1` input
//!
//! Takes a single `{TagUint, Value}` term.
//! OTP source: `encode_ber_tlv` (NIF, lines 1276-1318) and `ber_encode`
//! (lines 1027-1099).

use dreamvm_error::Exception;
use dreamvm_term::{Repr, Term};

// ---------------------------------------------------------------------------
// Error constructor
//
// OTP wraps `decode_ber_tlv_raw` errors into:
//   exit({error, {asn1, Reason}})
// Source: asn1rt_nif.erl lines 55-65.
// ---------------------------------------------------------------------------

fn exit_asn1(reason: &'static str) -> Exception {
    let reason_atom = Term::atom(reason.parse().expect("static atom literal"));
    let asn1_atom = Term::atom("asn1".parse().expect("static atom literal"));
    let inner = Term(Repr::Tuple(vec![asn1_atom, reason_atom]));
    let error_atom = Term::atom("error".parse().expect("static atom literal"));
    let outer = Term(Repr::Tuple(vec![error_atom, inner]));
    Exception::exit(outer)
}

// ---------------------------------------------------------------------------
// Tag decode
// ---------------------------------------------------------------------------

/// Decode the BER tag field. Returns `(tag_uint, constructed, new_pos)`.
///
/// OTP source: `ber_decode_tag`, lines 895-939.
///
/// Tag uint formula (short form, tag_num < 31):
///   `tag_uint = ((byte & 0xC0) << 10) | (byte & 0x1F)`
fn decode_tag(buf: &[u8], mut pos: usize) -> Result<(u32, bool, usize), Exception> {
    let first = buf[pos];
    let class_bits = (first & 0xC0) as u32;
    let constructed = (first & 0x20) != 0;
    let tag_num_raw = (first & 0x1F) as u32;

    if tag_num_raw < 31 {
        // Short form. OTP lines 905-907.
        let tag_uint = (class_bits << 10) | tag_num_raw;
        pos += 1;
        Ok((tag_uint, constructed, pos))
    } else {
        // Long form. OTP lines 908-937.
        // Need at least 2 more bytes after the first.
        if pos + 3 > buf.len() {
            return Err(exit_asn1("invalid_value"));
        }
        pos += 1;
        let mut tag_no: u32 = class_bits << 10;
        // First continuation byte: high bit signals a second continuation byte.
        // OTP line 926-928.
        let tmp = buf[pos] as u32;
        if tmp >= 128 {
            tag_no |= (tmp & 0x7F) << 7;
            pos += 1;
            if pos >= buf.len() {
                return Err(exit_asn1("invalid_value"));
            }
        }
        // Final continuation byte: high bit must be clear.
        // OTP lines 930-935.
        let tmp = buf[pos] as u32;
        if tmp >= 128 {
            return Err(exit_asn1("invalid_tag")); // tag number > 16K
        }
        tag_no |= tmp;
        pos += 1;
        Ok((tag_no, constructed, pos))
    }
}

// ---------------------------------------------------------------------------
// Value decode
// ---------------------------------------------------------------------------

/// Decode the BER length + value fields. Mutates `pos`. Returns `value_term`.
///
/// OTP source: `ber_decode_value`, lines 946-1018.
fn decode_value(
    buf: &[u8],
    pos: &mut usize,
    constructed: bool,
    depth: usize,
) -> Result<Term, Exception> {
    // Recursion depth limit (mirrors OTP's 8192-pointer-word stack heuristic).
    // OTP source: lines 955-958. Hard cap at 1024 levels -- no real DER
    // structure nests that deep.
    if depth > 1024 {
        return Err(exit_asn1("invalid_value"));
    }
    if *pos >= buf.len() {
        return Err(exit_asn1("invalid_length"));
    }

    let len_byte = buf[*pos];

    if len_byte & 0x80 == 0 {
        // Short definite length. OTP lines 960-961.
        let len = len_byte as usize;
        *pos += 1;
        decode_definite(buf, pos, constructed, len, depth)
    } else if len_byte == 0x80 {
        // Indefinite length. OTP lines 962-980.
        *pos += 1;
        if !constructed {
            // Primitive + indefinite is not valid. OTP: `ASN1_INDEF_LEN_ERROR`.
            return Err(exit_asn1("invalid_length"));
        }
        if *pos + 1 >= buf.len() {
            return Err(exit_asn1("invalid_length"));
        }
        let mut items: Vec<Term> = Vec::new();
        while !(*pos + 1 < buf.len() && buf[*pos] == 0 && buf[*pos + 1] == 0) {
            if *pos >= buf.len() {
                return Err(exit_asn1("invalid_length"));
            }
            let tlv = decode_tlv(buf, pos, depth + 1)?;
            items.push(tlv);
            if *pos + 1 > buf.len() {
                return Err(exit_asn1("invalid_length"));
            }
        }
        *pos += 2; // skip 0x00 0x00 end-of-contents
        Ok(vec_to_list(items))
    } else {
        // Long definite length. OTP lines 981-992.
        let len_of_len = (len_byte & 0x7F) as usize;
        if len_of_len > buf.len().saturating_sub(*pos + 1) {
            return Err(exit_asn1("invalid_length"));
        }
        *pos += 1;
        let mut len: u64 = 0;
        for _ in 0..len_of_len {
            // Overflow guard matching OTP line 988.
            if len >= (1u64 << 56) {
                return Err(exit_asn1("invalid_length"));
            }
            len = (len << 8) | (buf[*pos] as u64);
            *pos += 1;
        }
        let len = len as usize;
        decode_definite(buf, pos, constructed, len, depth)
    }
}

/// Decode a definite-length value. OTP lines 993-1017.
fn decode_definite(
    buf: &[u8],
    pos: &mut usize,
    constructed: bool,
    len: usize,
    depth: usize,
) -> Result<Term, Exception> {
    if len > buf.len().saturating_sub(*pos) {
        return Err(exit_asn1("invalid_value"));
    }
    if constructed {
        let end = *pos + len;
        if end > buf.len() {
            return Err(exit_asn1("invalid_length"));
        }
        let mut items: Vec<Term> = Vec::new();
        while *pos < end {
            let tlv = decode_tlv(buf, pos, depth + 1)?;
            items.push(tlv);
        }
        Ok(vec_to_list(items))
    } else {
        let bytes = buf[*pos..*pos + len].to_vec();
        *pos += len;
        Ok(Term(Repr::Binary(bytes)))
    }
}

/// Decode one TLV element from `buf[pos..]`, advancing `pos`.
///
/// OTP source: `ber_decode`, lines 863-889.
fn decode_tlv(buf: &[u8], pos: &mut usize, depth: usize) -> Result<Term, Exception> {
    if *pos + 2 > buf.len() {
        return Err(exit_asn1("invalid_value"));
    }
    let (tag_uint, constructed, new_pos) = decode_tag(buf, *pos)?;
    *pos = new_pos;
    if *pos >= buf.len() {
        return Err(exit_asn1("invalid_tag"));
    }
    let value = decode_value(buf, pos, constructed, depth)?;
    let tag_term = Term(Repr::Int(tag_uint as i64));
    Ok(Term(Repr::Tuple(vec![tag_term, value])))
}

// ---------------------------------------------------------------------------
// Public decode entrypoint
// ---------------------------------------------------------------------------

/// BIF implementation: `asn1rt_nif:decode_ber_tlv/1`.
///
/// Decodes one BER TLV from the head of `bin_term`, returns
/// `{TLV, RestBinary}`.
///
/// OTP source: `decode_ber_tlv_raw` (NIF, lines 1259-1274) wrapped by
/// Erlang `decode_ber_tlv/1` (lines 55-65) which converts `{error, Reason}`
/// into `exit({error, {asn1, Reason}})`.
pub fn decode_ber_tlv(bin_term: Term) -> Result<Term, Exception> {
    let bytes = match bin_term.0 {
        Repr::Binary(b) => b,
        _ => return Err(Exception::badarg_no_interner()),
    };
    let buf = bytes.as_slice();
    if buf.len() < 2 {
        return Err(exit_asn1("invalid_value"));
    }
    let mut pos: usize = 0;
    let tlv = decode_tlv(buf, &mut pos, 0)?;
    let rest = buf[pos..].to_vec();
    Ok(Term(Repr::Tuple(vec![tlv, Term(Repr::Binary(rest))])))
}

// ---------------------------------------------------------------------------
// Encode
// ---------------------------------------------------------------------------

/// BIF implementation: `asn1rt_nif:encode_ber_tlv/1`.
///
/// Encodes a `{TagUint, Value}` TLV term to a binary.
///
/// OTP source: `encode_ber_tlv` (NIF lines 1276-1318) and `ber_encode`
/// (lines 1027-1099).
pub fn encode_ber_tlv(tlv_term: Term) -> Result<Term, Exception> {
    let mut out: Vec<u8> = Vec::with_capacity(64);
    encode_tlv_into(&tlv_term, &mut out)?;
    Ok(Term(Repr::Binary(out)))
}

/// Encode one `{TagUint, Value}` TLV recursively into `out`.
///
/// OTP source: `ber_encode`, lines 1027-1099.
fn encode_tlv_into(tlv: &Term, out: &mut Vec<u8>) -> Result<(), Exception> {
    let (tag_term, value_term) = match &tlv.0 {
        Repr::Tuple(elems) if elems.len() == 2 => (&elems[0], &elems[1]),
        _ => return Err(Exception::badarg_no_interner()),
    };
    let tag_uint = match &tag_term.0 {
        Repr::Int(n) if *n >= 0 => *n as u32,
        _ => return Err(Exception::badarg_no_interner()),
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
        _ => return Err(Exception::badarg_no_interner()),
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

/// Collect a proper Erlang list term into a `Vec<Term>`.
///
/// Traverses the cons chain iteratively via a shared borrow on each cell's
/// tail. The borrow checker accepts `node = &cell.1` within the `Repr::Cons`
/// arm because `cell` is borrowed from `node`, and `node` is immediately
/// reassigned at the end of the arm -- no cross-iteration aliasing occurs.
fn iter_list(list: &Term) -> Result<Vec<Term>, Exception> {
    let mut result = Vec::new();
    let mut node = list;
    loop {
        match &node.0 {
            Repr::Nil => break,
            Repr::Cons(cell) => {
                result.push(cell.0.clone());
                node = &cell.1;
            }
            _ => return Err(Exception::badarg_no_interner()),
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
    // All vectors are verified against OTP 28.3 `asn1rt_nif:decode_ber_tlv/1`
    // and committed to the oracle TOML. See `tests/oracles/asn1_ber_oracle.toml`.
    //
    // Additional bytes derived from OTP public_key test suite:
    //   lib/public_key/test/public_key_SUITE_data/cacerts.pem (first cert).
    // -----------------------------------------------------------------------

    /// Helper: extract `{Tag, Value}` pair from a `{TLV, Rest}` decode result.
    fn unwrap_decode(result: Term) -> (Term, Term, Term) {
        let outer = match result.0 {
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
    /// Input:  <<2, 1, 0>>  (tag=0x02, len=1, value=0x00)
    /// Output: {{2, <<0>>}, <<>>}
    /// OTP verified: `asn1rt_nif:decode_ber_tlv(<<2,1,0>>)` -> `{{2,<<0>>},<<>>}`
    #[test]
    fn decode_integer_zero() {
        let input = Term(Repr::Binary(vec![0x02, 0x01, 0x00]));
        let result = decode_ber_tlv(input).expect("decode INTEGER zero");
        let (tag, value, rest) = unwrap_decode(result);
        assert_eq!(tag, Term(Repr::Int(2)), "UNIVERSAL INTEGER tag = 2");
        assert!(matches!(value.0, Repr::Binary(ref b) if b == &[0x00u8]));
        assert!(matches!(rest.0, Repr::Binary(ref b) if b.is_empty()));
    }

    /// UNIVERSAL PRIMITIVE NULL.
    /// Input:  <<5, 0>>  (tag=0x05, len=0)
    /// Output: {{5, <<>>}, <<>>}
    /// OTP verified: `asn1rt_nif:decode_ber_tlv(<<5,0>>)` -> `{{5,<<>>},<<>>}`
    #[test]
    fn decode_null() {
        let input = Term(Repr::Binary(vec![0x05, 0x00]));
        let result = decode_ber_tlv(input).expect("decode NULL");
        let (tag, value, rest) = unwrap_decode(result);
        assert_eq!(tag, Term(Repr::Int(5)), "NULL tag = 5");
        assert!(matches!(value.0, Repr::Binary(ref b) if b.is_empty()));
        assert!(matches!(rest.0, Repr::Binary(ref b) if b.is_empty()));
    }

    /// UNIVERSAL PRIMITIVE OID (Object Identifier), tag 6.
    /// SHA-256 OID bytes: 60 86 48 01 65 03 04 02 01 (9 bytes).
    /// Input:  <<6, 9, 0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x02, 0x01>>
    /// Tag byte 0x06: class=0x00 (UNIVERSAL), form=0 (PRIMITIVE), tag_num=6.
    ///   tag_uint = ((0x00) << 10) | 6 = 6.
    /// OTP verified: tag = 6, value = <<96,134,72,1,101,3,4,2,1>>.
    #[test]
    fn decode_oid() {
        let oid_bytes: Vec<u8> = vec![0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x02, 0x01];
        let mut input = vec![0x06, oid_bytes.len() as u8];
        input.extend_from_slice(&oid_bytes);
        let result = decode_ber_tlv(Term(Repr::Binary(input))).expect("decode OID");
        let (tag, value, _) = unwrap_decode(result);
        assert_eq!(tag, Term(Repr::Int(6)), "OID tag = 6");
        assert!(matches!(value.0, Repr::Binary(ref b) if b == &oid_bytes));
    }

    /// UNIVERSAL CONSTRUCTED SEQUENCE containing two INTEGERs.
    /// Bytes: 30 06  02 01 01  02 01 02
    /// Tag 0x30: class=0x00 (UNIVERSAL), form=0x20 (CONSTRUCTED), tag_num=0x10=16.
    ///   tag_uint = ((0x30 & 0xC0) << 10) | (0x30 & 0x1F) = (0 << 10) | 16 = 16.
    /// OTP verified: {{16, [{2, <<1>>}, {2, <<2>>}]}, <<>>}
    #[test]
    fn decode_sequence_two_ints() {
        let input = Term(Repr::Binary(vec![
            0x30, 0x06, // SEQUENCE, len=6
            0x02, 0x01, 0x01, // INTEGER 1
            0x02, 0x01, 0x02, // INTEGER 2
        ]));
        let result = decode_ber_tlv(input).expect("decode SEQUENCE");
        let (tag, value, rest) = unwrap_decode(result);
        assert_eq!(tag, Term(Repr::Int(16)), "SEQUENCE tag = 16");
        assert!(matches!(rest.0, Repr::Binary(ref b) if b.is_empty()));
        // Value must be list of 2 TLVs.
        let children = iter_list(&value).expect("value must be a list");
        assert_eq!(children.len(), 2);
        // Child 0: {2, <<1>>}
        let (c0_tag, c0_val, _) = unwrap_decode(Term(Repr::Tuple(vec![
            children[0].clone(),
            Term(Repr::Binary(vec![])), // dummy rest for unwrap helper
        ])));
        // unwrap_decode expects {{tag,val},rest} -- use inline match instead.
        let c0_elems = match children[0].0 {
            Repr::Tuple(ref e) => e.clone(),
            _ => panic!(),
        };
        assert_eq!(c0_elems[0], Term(Repr::Int(2)));
        assert!(matches!(c0_elems[1].0, Repr::Binary(ref b) if b == &[1u8]));
        let c1_elems = match children[1].0 {
            Repr::Tuple(ref e) => e.clone(),
            _ => panic!(),
        };
        assert_eq!(c1_elems[0], Term(Repr::Int(2)));
        assert!(matches!(c1_elems[1].0, Repr::Binary(ref b) if b == &[2u8]));

        // suppress unused variable warnings from the unwrap_decode path
        let _ = c0_tag;
        let _ = c0_val;
    }

    /// CONTEXT-SPECIFIC CONSTRUCTED [0], containing INTEGER 1.
    /// Bytes: A0 03  02 01 01
    /// Tag 0xA0: class=0x80 (CONTEXT), form=0x20 (CONSTRUCTED), tag_num=0.
    ///   tag_uint = ((0xA0 & 0xC0) << 10) | (0xA0 & 0x1F)
    ///            = (0x80 << 10) | 0x00 = 0x20000.
    /// OTP verified: {{131072, [{2, <<1>>}]}, <<>>}
    #[test]
    fn decode_context_specific_tag() {
        let input = Term(Repr::Binary(vec![
            0xA0, 0x03, // [0] EXPLICIT CONSTRUCTED, len=3
            0x02, 0x01, 0x01, // INTEGER 1
        ]));
        let result = decode_ber_tlv(input).expect("decode context-specific [0]");
        let (tag, value, _) = unwrap_decode(result);
        // 0x80 << 10 = 0x20000 = 131072
        assert_eq!(tag, Term(Repr::Int(0x20000)), "context [0] constructed tag");
        let children = iter_list(&value).expect("value must be a list");
        assert_eq!(children.len(), 1);
        let c_elems = match children[0].0 {
            Repr::Tuple(ref e) => e.clone(),
            _ => panic!(),
        };
        assert_eq!(c_elems[0], Term(Repr::Int(2))); // INTEGER
    }

    /// Roundtrip: decode then re-encode must be byte-equal.
    ///
    /// Bytes: 30 05  02 03 00 FF E1
    /// SEQUENCE containing one 3-byte INTEGER (value bytes 00 FF E1).
    /// OTP verified roundtrip.
    #[test]
    fn roundtrip_sequence_large_int() {
        let original: Vec<u8> = vec![
            0x30, 0x05, // SEQUENCE, len=5
            0x02, 0x03, 0x00, 0xFF, 0xE1, // INTEGER, 3-byte value
        ];
        let decoded =
            decode_ber_tlv(Term(Repr::Binary(original.clone()))).expect("decode for roundtrip");
        let tlv = match decoded.0 {
            Repr::Tuple(ref e) => e[0].clone(),
            _ => panic!("expected {{TLV, Rest}}"),
        };
        let re_encoded = encode_ber_tlv(tlv).expect("encode for roundtrip");
        let bytes = match re_encoded.0 {
            Repr::Binary(b) => b,
            _ => panic!("encode must return Binary"),
        };
        assert_eq!(bytes, original, "roundtrip must be byte-equal");
    }

    /// Roundtrip: context-specific [0] EXPLICIT.
    #[test]
    fn roundtrip_context_specific() {
        let original: Vec<u8> = vec![0xA0, 0x03, 0x02, 0x01, 0x01];
        let decoded =
            decode_ber_tlv(Term(Repr::Binary(original.clone()))).expect("decode context-specific");
        let tlv = match decoded.0 {
            Repr::Tuple(ref e) => e[0].clone(),
            _ => panic!(),
        };
        let re_encoded = encode_ber_tlv(tlv).expect("encode context-specific");
        let bytes = match re_encoded.0 {
            Repr::Binary(b) => b,
            _ => panic!(),
        };
        assert_eq!(bytes, original, "context-specific roundtrip");
    }

    /// Roundtrip: PRIVATE CONSTRUCTED [1], a DER SET-like structure.
    /// Bytes: E1 04  04 02 AA BB
    /// Tag 0xE1: class=0xC0 (PRIVATE), form=0x20 (CONSTRUCTED), tag_num=1.
    ///   tag_uint = ((0xC0 & 0xC0) << 10) | (0xE1 & 0x1F)
    ///            = (0xC0 << 10) | 1 = 0x30000 | 1 = 0x30001.
    #[test]
    fn roundtrip_private_constructed() {
        let original: Vec<u8> = vec![
            0xE1, 0x04, // PRIVATE CONSTRUCTED [1], len=4
            0x04, 0x02, 0xAA, 0xBB, // OCTET STRING, 2 bytes
        ];
        let decoded = decode_ber_tlv(Term(Repr::Binary(original.clone()))).expect("decode private");
        let (tag, _, _) = unwrap_decode(decoded.clone());
        // 0xC0 << 10 = 0x30000; tag_num = 1; tag_uint = 0x30001
        assert_eq!(tag, Term(Repr::Int(0x30001)));
        let tlv = match decoded.0 {
            Repr::Tuple(ref e) => e[0].clone(),
            _ => panic!(),
        };
        let re_encoded = encode_ber_tlv(tlv).expect("encode private");
        let bytes = match re_encoded.0 {
            Repr::Binary(b) => b,
            _ => panic!(),
        };
        assert_eq!(bytes, original, "private constructed roundtrip");
    }

    /// Long-form definite length (> 127 bytes content).
    /// Encodes OCTET STRING with 130 bytes.
    #[test]
    fn decode_long_form_length() {
        let content: Vec<u8> = (0u8..130).collect();
        let mut input = vec![
            0x04, // OCTET STRING (UNIVERSAL PRIMITIVE, tag=4)
            0x81, // long-form: 1 byte follows
            130u8,
        ];
        input.extend_from_slice(&content);
        let result = decode_ber_tlv(Term(Repr::Binary(input))).expect("decode long length");
        let (tag, value, _) = unwrap_decode(result);
        assert_eq!(tag, Term(Repr::Int(4)), "OCTET STRING tag = 4");
        assert!(matches!(value.0, Repr::Binary(ref b) if b == &content));
    }

    /// Trailing bytes in input are returned as the rest binary.
    #[test]
    fn decode_with_trailing_bytes() {
        let input = Term(Repr::Binary(vec![
            0x02, 0x01, 0x07, // INTEGER 7
            0xDE, 0xAD, // trailing (rest)
        ]));
        let result = decode_ber_tlv(input).expect("decode with trailing");
        let (_, _, rest) = unwrap_decode(result);
        assert!(
            matches!(rest.0, Repr::Binary(ref b) if b == &[0xDEu8, 0xAD]),
            "trailing bytes must appear in rest"
        );
    }

    /// Truncated input returns an error, not a panic.
    #[test]
    fn decode_truncated_returns_error() {
        let input = Term(Repr::Binary(vec![0x02])); // tag only, no length
        assert!(decode_ber_tlv(input).is_err(), "truncated must error");
    }

    /// Non-binary argument returns an error.
    #[test]
    fn decode_non_binary_returns_error() {
        let input = Term(Repr::Int(42));
        assert!(decode_ber_tlv(input).is_err(), "non-binary must error");
    }
}
