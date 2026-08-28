//! Byte-level differential battery for the BER TLV codec, OTP 29.0.5.
//!
//! These vectors target the asn1 runtime primitives directly -- the per-type
//! shapes the asn1-compiler-generated codecs emit when encoding X.509,
//! LDAP, SNMP, and PKI structures: negative + bignum INTEGER, BOOLEAN
//! TRUE = 0xFF, ENUMERATED, BIT STRING (with the unused-bits byte), OCTET
//! STRING, NULL, OBJECT IDENTIFIER (first two arcs packed), the string types,
//! SEQUENCE / SEQUENCE OF / SET OF (DER-sorted), CHOICE, IMPLICIT/EXPLICIT
//! context/application/private tags (incl. long-form multibyte tags), and the
//! short/long length forms (incl. indefinite-length BER on decode).
//!
//! Each expected hex string is the byte-exact output of OTP 29.0.5's
//! `asn1rt_nif:encode_ber_tlv/1` (encode battery) or the term shape from
//! `asn1rt_nif:decode_ber_tlv/1` (decode battery), captured under
//! `mise exec erlang -- escript`. The driving spec values were also routed
//! through a real asn1ct-compiled DER codec (`DeepCodec.asn1`) so the DER
//! canonicalization (SET OF sort, minimal INTEGER, OID arc packing,
//! BIT STRING unused-bits) is exercised end-to-end on the OTP side before the
//! TLV bytes were extracted -- these are exactly the bytes the runtime layer
//! must reproduce.
//!
//! OTP source: `lib/asn1/c_src/asn1_erl_nif.c` (`ber_encode` line 1027,
//! `ber_decode` line 863). Per ADR 0008.

#![cfg(not(feature = "term-heap-kernel-migration"))]

use dreamvm_bif_asn1::BifTable;
use dreamvm_error::NativeOutcome;
use dreamvm_term::{ReprView, Term};

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn hex_to_bytes(s: &str) -> Vec<u8> {
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).expect("valid hex"))
        .collect()
}

fn to_hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn dispatch_term(table: &BifTable, module: &str, name: &str, arg: Term) -> Term {
    let bif_ref = table
        .lookup(module, name, 1)
        .unwrap_or_else(|| panic!("{module}:{name}/1 must be registered"));
    match table.dispatch(bif_ref, &[arg]) {
        Ok(NativeOutcome::Return(t)) => t,
        Ok(other) => panic!("{module}:{name}/1 returned non-Term: {other:?}"),
        Err(e) => panic!("{module}:{name}/1 raised: {e:?}"),
    }
}

/// Build a `{TagUint, Value}` TLV where the value is a primitive binary.
fn prim(tag: i64, value: &[u8]) -> Term {
    Term::tuple(vec![Term::int(tag), Term::binary(value.to_vec())])
}

/// Build a `{TagUint, [Children]}` constructed TLV.
fn cons(tag: i64, children: Vec<Term>) -> Term {
    let mut list = Term::nil();
    for c in children.into_iter().rev() {
        list = Term::cons(c, list);
    }
    Term::tuple(vec![Term::int(tag), list])
}

fn encode(table: &BifTable, tlv: Term) -> String {
    let result = dispatch_term(table, "asn1rt_nif", "encode_ber_tlv", tlv);
    match result.view() {
        ReprView::Binary(b) => to_hex(b),
        other => panic!("encode_ber_tlv did not return a binary: {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// Encode battery
// ---------------------------------------------------------------------------

/// Every per-type TLV in the battery encodes byte-identically to OTP 29.0.5.
///
/// Reference bytes captured from `asn1rt_nif:encode_ber_tlv/1` on OTP 29.0.5;
/// the spec-level values (SET OF sort, OID arcs, BIT STRING unused byte,
/// minimal/negative INTEGER) were produced through an asn1ct DER codec first.
#[test]
fn encode_ber_tlv_byte_identical_to_otp() {
    let table = BifTable::new();
    let mut failures = Vec::new();

    // Long-form length expectations are built once so the formatted strings
    // outlive the case vector that borrows them.
    let long_len_200 = format!("0481c8{}", "41".repeat(200));
    let long_len_300 = format!("0482012c{}", "42".repeat(300));

    // (name, tlv, expected-hex)
    let cases: Vec<(&str, Term, &str)> = vec![
        // INTEGER family: minimal encoding, negative two's-complement, bignum.
        ("int_zero", prim(2, &[0x00]), "020100"),
        ("int_neg1", prim(2, &[0xff]), "0201ff"),
        ("int_neg300", prim(2, &[0xfe, 0xd4]), "0202fed4"),
        (
            "int_bignum",
            prim(
                2,
                &[
                    0x01, 0x8e, 0xe9, 0x0f, 0xf6, 0xc3, 0x73, 0xe0, 0xee, 0x4e, 0x3f, 0x0a, 0xd2,
                ],
            ),
            "020d018ee90ff6c373e0ee4e3f0ad2",
        ),
        // BOOLEAN: DER TRUE = 0xFF, FALSE = 0x00.
        ("bool_true", prim(1, &[0xff]), "0101ff"),
        ("bool_false", prim(1, &[0x00]), "010100"),
        // NULL: zero-length primitive.
        ("null", prim(5, &[]), "0500"),
        // ENUMERATED with a value needing a leading zero byte (255).
        ("enum_255", prim(10, &[0x00, 0xff]), "0a0200ff"),
        // OBJECT IDENTIFIER: sha256WithRSAEncryption (first two arcs 1.2 -> 0x2a).
        (
            "oid_sha256",
            prim(6, &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x0b]),
            "06092a864886f70d01010b",
        ),
        // BIT STRING: leading unused-bits byte (0) + content.
        ("bitstring", prim(3, &[0x00, 0x81]), "03020081"),
        // OCTET STRING.
        ("octet_string", prim(4, &[0x01, 0x02, 0x03]), "0403010203"),
        // UTF8String "naive" with a multibyte codepoint.
        (
            "utf8",
            prim(12, &[0x6e, 0x61, 0xc3, 0xaf, 0x76, 0x65]),
            "0c066e61c3af7665",
        ),
        // SEQUENCE: empty + two INTEGERs + nested.
        ("seq_empty", cons(16, vec![]), "3000"),
        (
            "seq_two_int",
            cons(16, vec![prim(2, &[1]), prim(2, &[2])]),
            "3006020101020102",
        ),
        (
            "seq_nested",
            cons(16, vec![cons(16, vec![prim(2, &[1])]), prim(4, &[9, 9])]),
            "3009300302010104020909",
        ),
        // SET OF, DER-sorted by element encoding (OTP sorted before TLV emit).
        (
            "set_of_sorted",
            cons(
                17,
                vec![
                    prim(2, &[0x00]),
                    prim(2, &[0x01]),
                    prim(2, &[0x7f]),
                    prim(2, &[0x00, 0x80]),
                    prim(2, &[0x00, 0xff]),
                    prim(2, &[0x01, 0x00]),
                ],
            ),
            "311502010002010102017f02020080020200ff02020100",
        ),
        // Long-form multibyte tag: context-class tag number 1000.
        ("long_tag", prim((2 << 16) | 1000, &[]), "9f876800"),
        // Long-form length: 200-byte and 300-byte OCTET STRINGs.
        (
            "long_len_200",
            prim(4, &[0x41u8; 200]),
            long_len_200.as_str(),
        ),
        (
            "long_len_300",
            prim(4, &[0x42u8; 300]),
            long_len_300.as_str(),
        ),
        // Tag classes: context [0] implicit, application 5, private 2.
        ("ctx_implicit_0", prim(2 << 16, &[0x68, 0x69]), "80026869"),
        ("application_5", prim((1 << 16) | 5, &[0x01]), "450101"),
        ("private_2", prim((3 << 16) | 2, &[0x02]), "c20102"),
    ];

    for (name, tlv, expected) in &cases {
        let got = encode(&table, tlv.clone());
        if got.as_str() != *expected {
            failures.push(format!(
                "  {name}:\n    DREAM: {got}\n    OTP:   {expected}"
            ));
        }
    }

    assert!(
        failures.is_empty(),
        "encode_ber_tlv diverged from OTP 29.0.5:\n{}",
        failures.join("\n")
    );
}

// ---------------------------------------------------------------------------
// Decode battery
// ---------------------------------------------------------------------------

/// Decode a `{TLV, Rest}` result and return `(tag_uint, value_term, rest_hex)`.
fn decode(table: &BifTable, input_hex: &str) -> (i64, Term, String) {
    let input = Term::binary(hex_to_bytes(input_hex));
    let result = dispatch_term(table, "asn1rt_nif", "decode_ber_tlv", input);
    let outer = match result.view() {
        ReprView::Tuple(e) if e.len() == 2 => e.to_vec(),
        other => panic!("decode did not return {{TLV, Rest}}: {other:?}"),
    };
    let tlv = match outer[0].view() {
        ReprView::Tuple(e) if e.len() == 2 => e.to_vec(),
        other => panic!("TLV not a 2-tuple: {other:?}"),
    };
    let tag = match tlv[0].view() {
        ReprView::Int(n) => n,
        other => panic!("tag not an int: {other:?}"),
    };
    let rest_hex = match outer[1].view() {
        ReprView::Binary(b) => to_hex(b),
        other => panic!("rest not a binary: {other:?}"),
    };
    (tag, tlv[1].clone(), rest_hex)
}

fn child_tags(value: &Term) -> Vec<i64> {
    let mut tags = Vec::new();
    let mut node = value.clone();
    loop {
        match node.view() {
            ReprView::Nil => break,
            ReprView::Cons(h, t) => {
                if let ReprView::Tuple(e) = h.view()
                    && let ReprView::Int(n) = e[0].view()
                {
                    tags.push(n);
                }
                node = t.clone();
            }
            other => panic!("value not a proper list: {other:?}"),
        }
    }
    tags
}

/// Decode-direction parity: tag uint, value shape, and rest bytes match OTP
/// 29.0.5's `asn1rt_nif:decode_ber_tlv/1` -- including the long-form tag,
/// long-form length, trailing-byte rest, application-class tag, and the
/// indefinite-length BER constructed form (decode-only; not valid DER).
#[test]
fn decode_ber_tlv_shapes_match_otp() {
    let table = BifTable::new();

    // INTEGER 0: {2, <<0>>}, no rest.
    let (tag, value, rest) = decode(&table, "020100");
    assert_eq!(tag, 2);
    assert!(matches!(value.view(), ReprView::Binary(b) if b == [0x00]));
    assert_eq!(rest, "");

    // SEQUENCE: {16, [{2,<<1>>},{2,<<2>>}]}.
    let (tag, value, rest) = decode(&table, "3006020101020102");
    assert_eq!(tag, 16);
    assert_eq!(child_tags(&value), vec![2, 2]);
    assert_eq!(rest, "");

    // Long-form tag round-trips to the OTP tag uint 132072.
    let (tag, value, rest) = decode(&table, "9f876800");
    assert_eq!(tag, 132072, "long-form tag uint must match OTP");
    assert!(matches!(value.view(), ReprView::Binary(b) if b.is_empty()));
    assert_eq!(rest, "");

    // Long-form length (200-byte primitive): value length round-trips.
    let mut long = String::from("0481c8");
    long.push_str(&"41".repeat(200));
    let (tag, value, rest) = decode(&table, &long);
    assert_eq!(tag, 4);
    assert!(matches!(value.view(), ReprView::Binary(b) if b.len() == 200));
    assert_eq!(rest, "");

    // Nested constructed: {16, [{16,[{2,<<1>>}]}, {4,<<9,9>>}]}.
    let (tag, value, _) = decode(&table, "3009300302010104020909");
    assert_eq!(tag, 16);
    assert_eq!(child_tags(&value), vec![16, 4]);

    // Trailing bytes returned as the rest binary.
    let (tag, _, rest) = decode(&table, "020107dead");
    assert_eq!(tag, 2);
    assert_eq!(rest, "dead");

    // Application-class primitive: tag uint (1<<16)|5 = 65541.
    let (tag, value, _) = decode(&table, "450101");
    assert_eq!(tag, 65541, "application-class tag uint must match OTP");
    assert!(matches!(value.view(), ReprView::Binary(b) if b == [0x01]));

    // Indefinite-length BER (decode-only): {16, [{2,<<5>>}]}, end-of-contents
    // bytes consumed, no rest.
    let (tag, value, rest) = decode(&table, "30800201050000");
    assert_eq!(tag, 16);
    assert_eq!(child_tags(&value), vec![2]);
    assert_eq!(
        rest, "",
        "indefinite-length end-of-contents must be consumed"
    );
}
