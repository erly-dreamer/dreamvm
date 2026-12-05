// Per-variant ETF decoder unit tests.
//
// Tests construct hand-assembled byte vectors (canonical wire spellings
// unless a case says otherwise) and assert the decoded Term, the typed
// error, or the cache-resolved value. Most wrap the bytes with the version
// prefix (0x83 = 131) via the `with_prefix` helper and decode through
// `decode_with_prefix`; some drive `decode_term` or
// `decode_term_resolving_cache_refs` directly. Where the byte layout needs
// to be clear, byte values are written as integer literals with inline
// comments referencing the OTP spec tag numbers.
//
// Coverage: every in-scope tag, including reject cases and
// truncated-input cases.

use erly_etf::DecodeError;
use erly_etf::{
    BigInt, BitBinary, EtfFloat, Export, NativeRecord, NewFun, Sign, Term, decode_term,
    decode_term_resolving_cache_refs, decode_with_prefix, encode_with_prefix,
};
use erly_symbols::{Atom, Pid, Port, Ref};

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Wrap a tag + data with the ETF version prefix byte (131).
fn with_prefix(mut v: Vec<u8>) -> Vec<u8> {
    let mut out = vec![131];
    out.append(&mut v);
    out
}

fn compress_raw_term(inner: &[u8]) -> Vec<u8> {
    use std::io::Write as _;

    let mut compressed = Vec::new();
    {
        let mut encoder =
            flate2::write::ZlibEncoder::new(&mut compressed, flate2::Compression::default());
        encoder.write_all(inner).unwrap();
        encoder.finish().unwrap();
    }
    let mut wrapper = vec![80];
    wrapper.extend_from_slice(&(inner.len() as u32).to_be_bytes());
    wrapper.extend_from_slice(&compressed);
    wrapper
}

// ---------------------------------------------------------------------------
// Primitive scalars
// ---------------------------------------------------------------------------

#[test]
fn small_integer_ext() {
    // tag 97, value 42
    let bytes = with_prefix(vec![97, 42]);
    assert_eq!(decode_with_prefix(&bytes).unwrap(), Term::SmallInteger(42));
}

#[test]
fn small_integer_ext_zero() {
    let bytes = with_prefix(vec![97, 0]);
    assert_eq!(decode_with_prefix(&bytes).unwrap(), Term::SmallInteger(0));
}

#[test]
fn small_integer_ext_max() {
    let bytes = with_prefix(vec![97, 255]);
    assert_eq!(decode_with_prefix(&bytes).unwrap(), Term::SmallInteger(255));
}

#[test]
fn integer_ext_positive() {
    // tag 98, value 1000 in big-endian i32
    let mut v = vec![98];
    v.extend_from_slice(&1000i32.to_be_bytes());
    assert_eq!(
        decode_with_prefix(&with_prefix(v)).unwrap(),
        Term::Integer(1000)
    );
}

#[test]
fn integer_ext_negative() {
    let mut v = vec![98];
    v.extend_from_slice(&(-99i32).to_be_bytes());
    assert_eq!(
        decode_with_prefix(&with_prefix(v)).unwrap(),
        Term::Integer(-99)
    );
}

#[test]
fn small_big_ext_positive() {
    // tag 110, n=3, sign=0 (positive), digits little-endian
    // value = 1 + 2*256 + 3*256^2 = 1 + 512 + 196608 = 197121
    let bytes = with_prefix(vec![110, 3, 0, 1, 2, 3]);
    let expected = Term::BigInt(BigInt {
        sign: Sign::Positive,
        digits: vec![1, 2, 3],
    });
    assert_eq!(decode_with_prefix(&bytes).unwrap(), expected);
}

#[test]
fn small_big_ext_negative() {
    let bytes = with_prefix(vec![110, 2, 1, 0xff, 0x01]);
    let expected = Term::BigInt(BigInt {
        sign: Sign::Negative,
        digits: vec![0xff, 0x01],
    });
    assert_eq!(decode_with_prefix(&bytes).unwrap(), expected);
}

#[test]
fn large_big_ext() {
    // tag 111, n=2 as u32, sign=0, digits
    let mut v = vec![111];
    v.extend_from_slice(&2u32.to_be_bytes()); // n = 2
    v.push(0); // sign = positive
    v.push(10);
    v.push(20);
    let expected = Term::BigInt(BigInt {
        sign: Sign::Positive,
        digits: vec![10, 20],
    });
    assert_eq!(decode_with_prefix(&with_prefix(v)).unwrap(), expected);
}

#[test]
fn new_float_ext() {
    // tag 70, 8 bytes IEEE 754 big-endian. Use an arbitrary non-special value
    // expressed via its bit pattern to sidestep clippy::approx_constant.
    // The bit pattern 0x4001_999A_999A_999A decodes to ~2.2.
    let bits: u64 = 0x4001_999A_999A_999A;
    let f = f64::from_bits(bits);
    let mut v = vec![70];
    v.extend_from_slice(&bits.to_be_bytes());
    let expected = EtfFloat::try_from(f).unwrap();
    assert_eq!(
        decode_with_prefix(&with_prefix(v)).unwrap(),
        Term::Float(expected)
    );
}

#[test]
fn new_float_ext_nan_rejected() {
    // NaN must be rejected per OTP semantics.
    let nan_bits: u64 = 0x7FF8_0000_0000_0001;
    let mut v = vec![70];
    v.extend_from_slice(&nan_bits.to_be_bytes());
    assert_eq!(
        decode_with_prefix(&with_prefix(v)).unwrap_err(),
        DecodeError::NonFiniteFloat
    );
}

#[test]
fn new_float_ext_infinity_rejected() {
    // Positive infinity must also be rejected.
    let inf_bits: u64 = f64::INFINITY.to_bits();
    let mut v = vec![70];
    v.extend_from_slice(&inf_bits.to_be_bytes());
    assert_eq!(
        decode_with_prefix(&with_prefix(v)).unwrap_err(),
        DecodeError::NonFiniteFloat
    );
}

#[test]
fn float_ext_legacy() {
    // tag 99, 31-byte ASCII float string, null-padded
    // "1.00000000000000000000e+00" is a valid %.20e representation of 1.0
    let s = b"1.00000000000000000000e+00";
    let mut v = vec![99];
    let mut padded = [0u8; 31];
    padded[..s.len()].copy_from_slice(s);
    v.extend_from_slice(&padded);
    match decode_with_prefix(&with_prefix(v)).unwrap() {
        Term::Float(ef) => assert_eq!(ef.value(), 1.0f64),
        _ => panic!("expected Float"),
    }
}

#[test]
fn float_ext_legacy_invalid() {
    let mut v = vec![99];
    let padded = [b'x'; 31]; // not a float
    v.extend_from_slice(&padded);
    assert_eq!(
        decode_with_prefix(&with_prefix(v)).unwrap_err(),
        DecodeError::InvalidLegacyFloat
    );
}

#[test]
fn decode_legacy_float_rejects_nan() {
    // FLOAT_EXT (tag 99) with "nan" in the 31-byte string field must be
    // rejected with NonFiniteFloat. EtfFloat carries a finite-only
    // invariant; OTP rejects non-finite values at sys_float.c:111 via
    // erts_isfinite(*fp).
    let s = b"nan";
    let mut v = vec![99];
    let mut padded = [0u8; 31];
    padded[..s.len()].copy_from_slice(s);
    v.extend_from_slice(&padded);
    let err = decode_with_prefix(&with_prefix(v)).unwrap_err();
    assert_eq!(err, DecodeError::NonFiniteFloat);
    assert_eq!(
        err.to_string(),
        "float value was NaN or Infinity; OTP does not emit non-finite floats"
    );
}

#[test]
fn decode_legacy_float_rejects_positive_infinity() {
    // FLOAT_EXT (tag 99) with "inf" must be rejected with NonFiniteFloat.
    let s = b"inf";
    let mut v = vec![99];
    let mut padded = [0u8; 31];
    padded[..s.len()].copy_from_slice(s);
    v.extend_from_slice(&padded);
    assert_eq!(
        decode_with_prefix(&with_prefix(v)).unwrap_err(),
        DecodeError::NonFiniteFloat
    );
}

#[test]
fn decode_legacy_float_rejects_negative_infinity() {
    // FLOAT_EXT (tag 99) with "-inf" must be rejected with NonFiniteFloat.
    let s = b"-inf";
    let mut v = vec![99];
    let mut padded = [0u8; 31];
    padded[..s.len()].copy_from_slice(s);
    v.extend_from_slice(&padded);
    assert_eq!(
        decode_with_prefix(&with_prefix(v)).unwrap_err(),
        DecodeError::NonFiniteFloat
    );
}

#[test]
fn atom_utf8_ext() {
    // tag 118, 2-byte length, UTF-8 bytes
    let name = "hello";
    let mut v = vec![118];
    v.extend_from_slice(&(name.len() as u16).to_be_bytes());
    v.extend_from_slice(name.as_bytes());
    assert_eq!(
        decode_with_prefix(&with_prefix(v)).unwrap(),
        Term::Atom(Atom::known("hello"))
    );
}

#[test]
fn small_atom_utf8_ext() {
    // tag 119, 1-byte length
    let name = "ok";
    let mut v = vec![119, name.len() as u8];
    v.extend_from_slice(name.as_bytes());
    assert_eq!(
        decode_with_prefix(&with_prefix(v)).unwrap(),
        Term::Atom(Atom::known("ok"))
    );
}

#[test]
fn atom_ext_latin1() {
    // tag 100, 2-byte length, Latin-1 bytes. The non-ASCII case exercises
    // the Latin-1 -> UTF-8 conversion; the ASCII one pins the common
    // distributed-atom spelling.
    let name = b"caf\xe9";
    let mut v = vec![100];
    v.extend_from_slice(&(name.len() as u16).to_be_bytes());
    v.extend_from_slice(name);
    assert_eq!(
        decode_with_prefix(&with_prefix(v)).unwrap(),
        Term::Atom(Atom::known("café"))
    );

    let name = b"nonode@nohost";
    let mut v = vec![100];
    v.extend_from_slice(&(name.len() as u16).to_be_bytes());
    v.extend_from_slice(name);
    assert_eq!(
        decode_with_prefix(&with_prefix(v)).unwrap(),
        Term::Atom(Atom::known("nonode@nohost"))
    );
}

#[test]
fn small_atom_ext_latin1() {
    // tag 115, 1-byte length. Non-ASCII bytes exercise the Latin-1 path.
    let name = b"na\xefve";
    let mut v = vec![115, name.len() as u8];
    v.extend_from_slice(name);
    assert_eq!(
        decode_with_prefix(&with_prefix(v)).unwrap(),
        Term::Atom(Atom::known("naïve"))
    );
}

// ---------------------------------------------------------------------------
// Compound terms
// ---------------------------------------------------------------------------

#[test]
fn small_tuple_empty() {
    // tag 104, arity=0
    let bytes = with_prefix(vec![104, 0]);
    assert_eq!(decode_with_prefix(&bytes).unwrap(), Term::Tuple(vec![]));
}

#[test]
fn small_tuple_two_elements() {
    // {ok, 42} = tag 104, arity=2, small_atom_utf8 "ok", small_int 42
    let mut v = vec![104, 2];
    v.extend_from_slice(&[119, 2, b'o', b'k']); // small_atom_utf8 "ok"
    v.extend_from_slice(&[97, 42]); // small_int 42
    assert_eq!(
        decode_with_prefix(&with_prefix(v)).unwrap(),
        Term::Tuple(vec![Term::Atom(Atom::known("ok")), Term::SmallInteger(42)])
    );
}

#[test]
fn large_tuple_ext() {
    // tag 105, arity=1 as u32
    let mut v = vec![105];
    v.extend_from_slice(&1u32.to_be_bytes());
    v.extend_from_slice(&[97, 7]); // small_int 7
    assert_eq!(
        decode_with_prefix(&with_prefix(v)).unwrap(),
        Term::Tuple(vec![Term::SmallInteger(7)])
    );
}

#[test]
fn nil_ext() {
    let bytes = with_prefix(vec![106]);
    assert_eq!(decode_with_prefix(&bytes).unwrap(), Term::Nil);
}

#[test]
fn list_ext_proper() {
    // [1, 2] = LIST_EXT len=2, small_int 1, small_int 2, NIL tail
    let mut v = vec![108];
    v.extend_from_slice(&2u32.to_be_bytes());
    v.extend_from_slice(&[97, 1, 97, 2]); // elements
    v.push(106); // NIL tail
    let expected = Term::List {
        elements: vec![Term::SmallInteger(1), Term::SmallInteger(2)],
        tail: Box::new(Term::Nil),
    };
    assert_eq!(decode_with_prefix(&with_prefix(v)).unwrap(), expected);
}

#[test]
fn list_ext_improper() {
    // [1 | 2] = LIST_EXT len=1, small_int 1, tail = small_int 2
    let mut v = vec![108];
    v.extend_from_slice(&1u32.to_be_bytes());
    v.extend_from_slice(&[97, 1]); // element
    v.extend_from_slice(&[97, 2]); // non-nil tail
    let expected = Term::List {
        elements: vec![Term::SmallInteger(1)],
        tail: Box::new(Term::SmallInteger(2)),
    };
    assert_eq!(decode_with_prefix(&with_prefix(v)).unwrap(), expected);
}

#[test]
fn string_ext_decodes_to_list_of_small_ints() {
    // STRING_EXT "ab" = tag 107, len=2, 97, 98
    let v = vec![107, 0, 2, 97, 98];
    let expected = Term::List {
        elements: vec![Term::SmallInteger(97), Term::SmallInteger(98)],
        tail: Box::new(Term::Nil),
    };
    assert_eq!(decode_with_prefix(&with_prefix(v)).unwrap(), expected);
}

#[test]
fn string_ext_empty() {
    // STRING_EXT with len=0 decodes to Nil (matches OTP's `if (n == 0) { *objp = NIL }`
    // in external.c). The encoder normalises Nil to NIL_EXT, so round-trip is correct.
    let v = vec![107, 0, 0];
    assert_eq!(decode_with_prefix(&with_prefix(v)).unwrap(), Term::Nil);
}

#[test]
fn binary_ext() {
    // tag 109, len=3, bytes
    let mut v = vec![109];
    v.extend_from_slice(&3u32.to_be_bytes());
    v.extend_from_slice(&[0xDE, 0xAD, 0xBE]);
    assert_eq!(
        decode_with_prefix(&with_prefix(v)).unwrap(),
        Term::Binary(vec![0xDE, 0xAD, 0xBE])
    );
}

#[test]
fn binary_ext_empty() {
    let mut v = vec![109];
    v.extend_from_slice(&0u32.to_be_bytes());
    assert_eq!(
        decode_with_prefix(&with_prefix(v)).unwrap(),
        Term::Binary(vec![])
    );
}

#[test]
fn bit_binary_ext() {
    // tag 77, len=2, bits=5 (5 significant bits in last byte), data
    let mut v = vec![77];
    v.extend_from_slice(&2u32.to_be_bytes());
    v.push(5); // bits_in_last_byte
    v.extend_from_slice(&[0xFF, 0xA0]);
    let expected = BitBinary::new(vec![0xFF, 0xA0], 5).unwrap();
    assert_eq!(
        decode_with_prefix(&with_prefix(v)).unwrap(),
        Term::BitBinary(expected)
    );
}

#[test]
fn map_ext_empty() {
    let mut v = vec![116];
    v.extend_from_slice(&0u32.to_be_bytes());
    assert_eq!(
        decode_with_prefix(&with_prefix(v)).unwrap(),
        Term::Map(vec![])
    );
}

#[test]
fn map_ext_one_pair() {
    // #{ok => 1}
    let mut v = vec![116];
    v.extend_from_slice(&1u32.to_be_bytes());
    v.extend_from_slice(&[119, 2, b'o', b'k']); // key: atom "ok"
    v.extend_from_slice(&[97, 1]); // value: small_int 1
    assert_eq!(
        decode_with_prefix(&with_prefix(v)).unwrap(),
        Term::Map(vec![(Term::Atom(Atom::known("ok")), Term::SmallInteger(1))])
    );
}

#[test]
fn map_ext_duplicate_key_rejected() {
    // #{ok => 1, ok => 2} -- duplicate key with distinct values, so the
    // rejection can only come from key repetition, not pair repetition.
    let mut v = vec![116];
    v.extend_from_slice(&2u32.to_be_bytes());
    v.extend_from_slice(&[119, 2, b'o', b'k']);
    v.extend_from_slice(&[97, 1]);
    v.extend_from_slice(&[119, 2, b'o', b'k']);
    v.extend_from_slice(&[97, 2]);
    assert_eq!(
        decode_with_prefix(&with_prefix(v)).unwrap_err(),
        DecodeError::DuplicateMapKey
    );
}

// ---------------------------------------------------------------------------
// Identity terms
// ---------------------------------------------------------------------------

fn make_node_utf8_atom(name: &str) -> Vec<u8> {
    let mut v = vec![119, name.len() as u8];
    v.extend_from_slice(name.as_bytes());
    v
}

#[test]
fn new_pid_ext() {
    // tag 88 + node atom + id u32 + serial u32 + creation u32
    let mut v = vec![88];
    v.extend_from_slice(&make_node_utf8_atom("nonode@nohost"));
    v.extend_from_slice(&100u32.to_be_bytes()); // id
    v.extend_from_slice(&0u32.to_be_bytes()); // serial
    v.extend_from_slice(&1u32.to_be_bytes()); // creation (non-zero)
    let pid = Pid::new(Atom::known("nonode@nohost"), 100, 0, 1);
    assert_eq!(decode_with_prefix(&with_prefix(v)).unwrap(), Term::Pid(pid));
}

#[test]
fn pid_ext_creation_in_range() {
    // tag 103 + node + id u32 + serial u32 + creation u8
    // PID_EXT creation byte must be 0..=3 (OTP is_tiny_creation).
    let mut v = vec![103];
    v.extend_from_slice(&make_node_utf8_atom("nonode@nohost"));
    v.extend_from_slice(&5u32.to_be_bytes()); // id
    v.extend_from_slice(&0u32.to_be_bytes()); // serial
    v.push(3u8); // creation byte = 3 (maximum valid tiny creation)
    let pid = Pid::new(Atom::known("nonode@nohost"), 5, 0, 3);
    assert_eq!(decode_with_prefix(&with_prefix(v)).unwrap(), Term::Pid(pid));
}

#[test]
fn pid_ext_creation_out_of_range_rejected() {
    // creation byte = 4 exceeds the tiny-creation range; OTP rejects it.
    let mut v = vec![103];
    v.extend_from_slice(&make_node_utf8_atom("nonode@nohost"));
    v.extend_from_slice(&5u32.to_be_bytes()); // id
    v.extend_from_slice(&0u32.to_be_bytes()); // serial
    v.push(4u8); // creation = 4 > 3, invalid
    assert_eq!(
        decode_with_prefix(&with_prefix(v)).unwrap_err(),
        DecodeError::InvalidCreation { tag: 103, value: 4 }
    );
}

#[test]
fn port_ext_creation_out_of_range_rejected() {
    // PORT_EXT (tag 102): creation byte = 4 must be rejected.
    let mut v = vec![102];
    v.extend_from_slice(&make_node_utf8_atom("nonode@nohost"));
    v.extend_from_slice(&1u32.to_be_bytes()); // id
    v.push(4u8); // creation = 4 > 3, invalid
    assert_eq!(
        decode_with_prefix(&with_prefix(v)).unwrap_err(),
        DecodeError::InvalidCreation { tag: 102, value: 4 }
    );
}

#[test]
fn new_reference_ext_creation_out_of_range_rejected() {
    // NEW_REFERENCE_EXT (tag 114): creation byte = 4 must be rejected.
    let mut v = vec![114];
    v.extend_from_slice(&1u16.to_be_bytes()); // len = 1 id word
    v.extend_from_slice(&make_node_utf8_atom("nonode@nohost"));
    v.push(4u8); // creation = 4 > 3, invalid
    v.extend_from_slice(&77u32.to_be_bytes()); // id word
    assert_eq!(
        decode_with_prefix(&with_prefix(v)).unwrap_err(),
        DecodeError::InvalidCreation { tag: 114, value: 4 }
    );
}

#[test]
fn reference_ext_creation_out_of_range_rejected() {
    // REFERENCE_EXT (tag 101): creation byte = 4 must be rejected.
    let mut v = vec![101];
    v.extend_from_slice(&make_node_utf8_atom("nonode@nohost"));
    v.extend_from_slice(&55u32.to_be_bytes()); // id
    v.push(4u8); // creation = 4 > 3, invalid
    assert_eq!(
        decode_with_prefix(&with_prefix(v)).unwrap_err(),
        DecodeError::InvalidCreation { tag: 101, value: 4 }
    );
}

/// `creation = 0` is accepted per ADR 0012. OTP emits it for
/// local-encoding fast paths and for non-distributed nodes.
#[test]
fn pid_creation_zero_accepted() {
    let mut v = vec![88];
    v.extend_from_slice(&make_node_utf8_atom("nonode@nohost"));
    v.extend_from_slice(&7u32.to_be_bytes()); // id
    v.extend_from_slice(&0u32.to_be_bytes()); // serial
    v.extend_from_slice(&0u32.to_be_bytes()); // creation = 0
    let pid = Pid::new(Atom::known("nonode@nohost"), 7, 0, 0);
    assert_eq!(decode_with_prefix(&with_prefix(v)).unwrap(), Term::Pid(pid));
}

#[test]
fn v4_port_ext() {
    // tag 120 + node + id u64 + creation u32
    let mut v = vec![120];
    v.extend_from_slice(&make_node_utf8_atom("nonode@nohost"));
    v.extend_from_slice(&999u64.to_be_bytes()); // id
    v.extend_from_slice(&2u32.to_be_bytes()); // creation
    let port = Port::new(Atom::known("nonode@nohost"), 999, 2);
    assert_eq!(
        decode_with_prefix(&with_prefix(v)).unwrap(),
        Term::Port(port)
    );
}

#[test]
fn new_port_ext_widens_to_v4() {
    // tag 89 + node + id u32 + creation u32
    let mut v = vec![89];
    v.extend_from_slice(&make_node_utf8_atom("nonode@nohost"));
    v.extend_from_slice(&42u32.to_be_bytes()); // id (widens to u64)
    v.extend_from_slice(&3u32.to_be_bytes()); // creation
    let port = Port::new(Atom::known("nonode@nohost"), 42u64, 3);
    assert_eq!(
        decode_with_prefix(&with_prefix(v)).unwrap(),
        Term::Port(port)
    );
}

#[test]
fn newer_reference_ext() {
    // tag 90 + len u16 + node + creation u32 + len * u32
    let mut v = vec![90];
    v.extend_from_slice(&2u16.to_be_bytes()); // len = 2 id words
    v.extend_from_slice(&make_node_utf8_atom("nonode@nohost"));
    v.extend_from_slice(&1u32.to_be_bytes()); // creation
    v.extend_from_slice(&100u32.to_be_bytes());
    v.extend_from_slice(&200u32.to_be_bytes());
    let r = Ref::new(Atom::known("nonode@nohost"), 1, &[100, 200]).unwrap();
    assert_eq!(
        decode_with_prefix(&with_prefix(v)).unwrap(),
        Term::Reference(r)
    );
}

#[test]
fn newer_reference_ext_accepts_five_id_words() {
    let ids: [u32; 5] = [10, 20, 30, 40, 50];
    let mut v = vec![90];
    v.extend_from_slice(&5u16.to_be_bytes());
    v.extend_from_slice(&make_node_utf8_atom("nonode@nohost"));
    v.extend_from_slice(&1u32.to_be_bytes());
    for id in ids {
        v.extend_from_slice(&id.to_be_bytes());
    }
    let r = Ref::new(Atom::known("nonode@nohost"), 1, &ids).unwrap();
    assert_eq!(
        decode_with_prefix(&with_prefix(v)).unwrap(),
        Term::Reference(r)
    );
}

#[test]
fn newer_reference_ext_preserves_a_wide_first_word() {
    // NEWER_REFERENCE_EXT may carry an external reference whose first word
    // exceeds the 18-bit local-reference range. Only a VM-aware decoder can
    // reject the exact-current-node case; this source-erased decoder retains
    // the external value.
    let mut v = vec![90];
    v.extend_from_slice(&1u16.to_be_bytes());
    v.extend_from_slice(&make_node_utf8_atom("remote@host"));
    v.extend_from_slice(&7u32.to_be_bytes());
    v.extend_from_slice(&(1u32 << 18).to_be_bytes());
    let r = Ref::new(Atom::known("remote@host"), 7, &[1u32 << 18]).unwrap();
    assert_eq!(
        decode_with_prefix(&with_prefix(v)).unwrap(),
        Term::Reference(r)
    );
}

#[test]
fn newer_reference_ext_too_many_ids() {
    let mut v = vec![90];
    v.extend_from_slice(&6u16.to_be_bytes()); // len = 6 exceeds cap of 5
    v.extend_from_slice(&make_node_utf8_atom("nonode@nohost"));
    v.extend_from_slice(&1u32.to_be_bytes()); // creation
    for _ in 0..6 {
        v.extend_from_slice(&1u32.to_be_bytes());
    }
    assert_eq!(
        decode_with_prefix(&with_prefix(v)).unwrap_err(),
        DecodeError::RefTooManyIds
    );
}

#[test]
fn new_reference_ext_widens() {
    // tag 114 + len u16 + node + creation u8 + len * u32
    let mut v = vec![114];
    v.extend_from_slice(&1u16.to_be_bytes()); // len = 1
    v.extend_from_slice(&make_node_utf8_atom("nonode@nohost"));
    v.push(2u8); // creation (u8, widens to u32)
    v.extend_from_slice(&77u32.to_be_bytes()); // id word
    let r = Ref::new(Atom::known("nonode@nohost"), 2, &[77]).unwrap();
    assert_eq!(
        decode_with_prefix(&with_prefix(v)).unwrap(),
        Term::Reference(r)
    );
}

#[test]
fn new_reference_ext_accepts_five_id_words() {
    let ids: [u32; 5] = [10, 20, 30, 40, 50];
    let mut v = vec![114];
    v.extend_from_slice(&5u16.to_be_bytes());
    v.extend_from_slice(&make_node_utf8_atom("nonode@nohost"));
    v.push(2u8);
    for id in ids {
        v.extend_from_slice(&id.to_be_bytes());
    }
    let r = Ref::new(Atom::known("nonode@nohost"), 2, &ids).unwrap();
    assert_eq!(
        decode_with_prefix(&with_prefix(v)).unwrap(),
        Term::Reference(r)
    );
}

#[test]
fn reference_ext_single_id() {
    // tag 101 + node + id u32 + creation u8
    let mut v = vec![101];
    v.extend_from_slice(&make_node_utf8_atom("nonode@nohost"));
    v.extend_from_slice(&55u32.to_be_bytes()); // id
    v.push(3u8); // creation
    let r = Ref::new(Atom::known("nonode@nohost"), 3, &[55]).unwrap();
    assert_eq!(
        decode_with_prefix(&with_prefix(v)).unwrap(),
        Term::Reference(r)
    );
}

#[test]
fn legacy_reference_first_word_must_fit_18_bits() {
    let max = (1u32 << 18) - 1;
    let mut accepted = vec![101];
    accepted.extend_from_slice(&make_node_utf8_atom("remote@host"));
    accepted.extend_from_slice(&max.to_be_bytes());
    accepted.push(0);
    let expected = Ref::new(Atom::known("remote@host"), 0, &[max]).unwrap();
    assert_eq!(
        decode_with_prefix(&with_prefix(accepted)).unwrap(),
        Term::Reference(expected)
    );

    let mut rejected = vec![101];
    rejected.extend_from_slice(&make_node_utf8_atom("remote@host"));
    rejected.extend_from_slice(&(1u32 << 18).to_be_bytes());
    rejected.push(0);
    assert_eq!(
        decode_with_prefix(&with_prefix(rejected)).unwrap_err(),
        DecodeError::InvalidLegacyReferenceFirstWord {
            tag: 101,
            value: 1u32 << 18,
        }
    );
}

#[test]
fn legacy_new_reference_first_word_must_fit_18_bits() {
    let mut rejected = vec![114];
    rejected.extend_from_slice(&1u16.to_be_bytes());
    rejected.extend_from_slice(&make_node_utf8_atom("remote@host"));
    rejected.push(0);
    rejected.extend_from_slice(&(1u32 << 18).to_be_bytes());
    assert_eq!(
        decode_with_prefix(&with_prefix(rejected)).unwrap_err(),
        DecodeError::InvalidLegacyReferenceFirstWord {
            tag: 114,
            value: 1u32 << 18,
        }
    );
}

// ---------------------------------------------------------------------------
// EXPORT_EXT and NEW_FUN_EXT
// ---------------------------------------------------------------------------

#[test]
fn export_ext() {
    // tag 113 + module atom + function atom + arity SMALL_INTEGER_EXT
    let mut v = vec![113];
    v.extend_from_slice(&make_node_utf8_atom("erlang")); // module
    v.extend_from_slice(&make_node_utf8_atom("self")); // function
    v.extend_from_slice(&[97, 0]); // arity = 0
    assert_eq!(
        decode_with_prefix(&with_prefix(v)).unwrap(),
        Term::Export(Export {
            module: Atom::known("erlang"),
            function: Atom::known("self"),
            arity: 0,
        })
    );
}

#[test]
fn export_ext_integer_ext_arity() {
    // EXPORT_EXT where arity is encoded as INTEGER_EXT (tag 98) carrying a
    // small non-negative value. OTP decodes arity via the generic term
    // decoder then validates is_small + arity >= 0; INTEGER_EXT is accepted.
    let mut v = vec![113]; // EXPORT_EXT
    v.extend_from_slice(&make_node_utf8_atom("erlang")); // module
    v.extend_from_slice(&make_node_utf8_atom("abs")); // function
    v.extend_from_slice(&[98]); // INTEGER_EXT tag
    v.extend_from_slice(&3u32.to_be_bytes()); // arity = 3 as i32
    assert_eq!(
        decode_with_prefix(&with_prefix(v)).unwrap(),
        Term::Export(Export {
            module: Atom::known("erlang"),
            function: Atom::known("abs"),
            arity: 3,
        })
    );
}

#[test]
fn export_ext_small_big_arity_is_accepted() {
    // OTP's decoder validates `is_small(temp) && arity >= 0` via the generic
    // term decoder (external.c:5000-5007), so any tag that produces a
    // fixnum-range value is accepted -- including SMALL_BIG_EXT for a
    // small magnitude. OTP's own encoder never emits this shape, but a
    // tool builder writing a custom encoder can, and the decoder must
    // accept what OTP accepts.
    let mut v = vec![113]; // EXPORT_EXT
    v.extend_from_slice(&make_node_utf8_atom("erlang"));
    v.extend_from_slice(&make_node_utf8_atom("abs"));
    // SMALL_BIG_EXT: tag 110, n=1, sign=0, digit=5 -> arity 5.
    v.extend_from_slice(&[110, 1, 0, 5]);
    assert_eq!(
        decode_with_prefix(&with_prefix(v)).unwrap(),
        Term::Export(Export {
            module: Atom::known("erlang"),
            function: Atom::known("abs"),
            arity: 5,
        })
    );
}

#[test]
fn export_ext_arity_over_255_is_rejected() {
    // OTP's EXPORT_EXT decode validates only `is_small(temp) && arity >= 0`
    // (external.c) and would accept 256. erly's `Export::arity` is `u8`, so
    // the decoder rejects rather than truncating -- a divergence from OTP in
    // the strict direction, pinned here so it stays deliberate.
    let mut v = vec![113]; // EXPORT_EXT
    v.extend_from_slice(&make_node_utf8_atom("erlang"));
    v.extend_from_slice(&make_node_utf8_atom("abs"));
    v.extend_from_slice(&[98]); // INTEGER_EXT tag
    v.extend_from_slice(&256i32.to_be_bytes()); // arity = 256
    assert!(matches!(
        decode_with_prefix(&with_prefix(v)),
        Err(DecodeError::InvalidExportArity)
    ));
}

#[test]
fn export_ext_negative_arity_is_rejected() {
    // OTP rejects `arity < 0` too (external.c), so this one matches OTP.
    let mut v = vec![113]; // EXPORT_EXT
    v.extend_from_slice(&make_node_utf8_atom("erlang"));
    v.extend_from_slice(&make_node_utf8_atom("abs"));
    v.extend_from_slice(&[98]); // INTEGER_EXT tag
    v.extend_from_slice(&(-1i32).to_be_bytes());
    assert!(matches!(
        decode_with_prefix(&with_prefix(v)),
        Err(DecodeError::InvalidExportArity)
    ));
}

#[test]
fn export_ext_truncated_arity_read_reports_truncated() {
    // A framing failure while reading the arity field surfaces as
    // `Truncated`, not `InvalidExportArity`: only the value validation
    // (outside `0..=255`) is an arity error, matching how the module and
    // function fields propagate their reader errors.
    let mut v = vec![113]; // EXPORT_EXT
    v.extend_from_slice(&make_node_utf8_atom("erlang"));
    v.extend_from_slice(&make_node_utf8_atom("abs"));
    v.extend_from_slice(&[98]); // INTEGER_EXT tag, body missing
    assert_eq!(
        decode_with_prefix(&with_prefix(v)),
        Err(DecodeError::Truncated)
    );
}

#[test]
fn export_ext_nil_arity_is_an_arity_error() {
    // NIL_EXT decodes as a term at its own tag, but the arity slot
    // requires an integer. Pinned OTP 29.1.2 rejects this vector with
    // `badarg`, so the classification is the arity error, not
    // `UnknownTag` for a tag the decoder knows.
    let mut v = vec![113]; // EXPORT_EXT
    v.extend_from_slice(&make_node_utf8_atom("erlang"));
    v.extend_from_slice(&make_node_utf8_atom("abs"));
    v.push(106); // NIL_EXT in the arity slot
    assert_eq!(
        decode_with_prefix(&with_prefix(v)),
        Err(DecodeError::InvalidExportArity)
    );
}

#[test]
fn export_ext_arity_bignum_above_i32_is_an_arity_error() {
    // OTP accepts bignum arities (this exact vector decodes on pinned
    // OTP 29.1.2, displaying the low 32 bits), so rejecting it is part
    // of erly's documented strict divergence on arity range; the value
    // classifies as the arity error rather than the shared reader's
    // storage-range error.
    let mut v = vec![113]; // EXPORT_EXT
    v.extend_from_slice(&make_node_utf8_atom("erlang"));
    v.extend_from_slice(&make_node_utf8_atom("abs"));
    // SMALL_BIG_EXT: n=5, sign=0, digits little-endian 0xFFFFFFFF0F,
    // which is 68719476735 and beyond i32.
    v.extend_from_slice(&[110, 5, 0, 0xFF, 0xFF, 0xFF, 0xFF, 0x0F]);
    assert_eq!(
        decode_with_prefix(&with_prefix(v)),
        Err(DecodeError::InvalidExportArity)
    );
}

#[test]
fn new_fun_ext_small_big_old_fields_accepted_when_in_range() {
    // NEW_FUN_EXT with old_index / old_uniq encoded as SMALL_BIG_EXT. Both
    // values fit i32; both must decode successfully (fidelity with OTP's
    // `dec_term + is_small` validation at external.c:5115-5130).
    let uniq = [1u8, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16];
    let mut payload: Vec<u8> = Vec::new();
    payload.push(2u8); // arity
    payload.extend_from_slice(&uniq);
    payload.extend_from_slice(&0u32.to_be_bytes()); // index
    payload.extend_from_slice(&0u32.to_be_bytes()); // num_free
    payload.extend_from_slice(&make_node_utf8_atom("mymod"));
    // old_index = 7 as SMALL_BIG_EXT
    payload.extend_from_slice(&[110, 1, 0, 7]);
    // old_uniq = -3 as SMALL_BIG_EXT (sign byte != 0 -> negative)
    payload.extend_from_slice(&[110, 1, 1, 3]);
    // pid
    payload.push(88); // NEW_PID_EXT
    payload.extend_from_slice(&make_node_utf8_atom("nonode@nohost"));
    payload.extend_from_slice(&0u32.to_be_bytes());
    payload.extend_from_slice(&0u32.to_be_bytes());
    payload.extend_from_slice(&1u32.to_be_bytes());

    let size = (4 + payload.len()) as u32;
    let mut v = vec![112]; // NEW_FUN_EXT
    v.extend_from_slice(&size.to_be_bytes());
    v.extend_from_slice(&payload);

    let expected_pid = Pid::new(Atom::known("nonode@nohost"), 0, 0, 1);
    let decoded = decode_with_prefix(&with_prefix(v)).unwrap();
    match &decoded {
        Term::NewFun(nf) => {
            assert_eq!(nf.old_index, 7);
            assert_eq!(nf.old_uniq, -3);
            assert_eq!(nf.pid, expected_pid);
        }
        other => panic!("expected NewFun, got {other:?}"),
    }
}

#[test]
fn new_fun_ext_small_big_old_field_overflow_surfaces_typed_error() {
    // SMALL_BIG_EXT carrying 8 nonzero digit bytes (value way beyond i32).
    // Must surface IntegerOutOfRangeI32 rather than silently truncating.
    let uniq = [0u8; 16];
    let mut payload: Vec<u8> = Vec::new();
    payload.push(0u8);
    payload.extend_from_slice(&uniq);
    payload.extend_from_slice(&0u32.to_be_bytes());
    payload.extend_from_slice(&0u32.to_be_bytes());
    payload.extend_from_slice(&make_node_utf8_atom("m"));
    // old_index = 0xFFFFFFFFFFFFFFFF as SMALL_BIG_EXT (8 0xFF digits).
    payload.push(110);
    payload.push(8);
    payload.push(0);
    payload.extend_from_slice(&[0xFFu8; 8]);
    // old_uniq doesn't matter; we should fail at old_index.
    payload.extend_from_slice(&[97, 0]);
    payload.push(88);
    payload.extend_from_slice(&make_node_utf8_atom("nonode@nohost"));
    payload.extend_from_slice(&0u32.to_be_bytes());
    payload.extend_from_slice(&0u32.to_be_bytes());
    payload.extend_from_slice(&1u32.to_be_bytes());
    let size = (4 + payload.len()) as u32;
    let mut v = vec![112];
    v.extend_from_slice(&size.to_be_bytes());
    v.extend_from_slice(&payload);
    assert_eq!(
        decode_with_prefix(&with_prefix(v)).unwrap_err(),
        DecodeError::IntegerOutOfRangeI32
    );
}

#[test]
fn large_big_ext_oversized_digit_count_rejected_before_body_is_read() {
    // OTP's `decoded_size` pass caps LARGE_BIG_EXT at BIG_ARITY_MAX *
    // sizeof(ErtsDigit) before any allocation (external.c:6115-6121).
    // 64-bit BEAM: 65535 * 8 = 524280 bytes. We mirror that cap so an
    // oversized declaration is rejected like OTP's.
    // Build a minimal LARGE_BIG_EXT header declaring a 1 MiB digit array.
    // The fixture supplies no payload bytes at all, so the cap error
    // firing shows the check precedes the body read; it does not by
    // itself measure allocation.
    let declared: u32 = 1_048_576;
    let mut v = vec![111]; // LARGE_BIG_EXT
    v.extend_from_slice(&declared.to_be_bytes());
    // We do NOT supply the payload; the cap check must fire first.
    let err = decode_with_prefix(&with_prefix(v)).unwrap_err();
    match err {
        DecodeError::BigIntTooLarge { declared: d, cap } => {
            assert_eq!(d, declared as usize);
            assert_eq!(cap, 65535 * 8);
        }
        other => panic!("expected BigIntTooLarge, got {other:?}"),
    }
}

#[test]
fn new_fun_ext_basic() {
    // Build a minimal NEW_FUN_EXT with 0 free vars.
    // Layout: tag(1) size(4) arity(1) uniq(16) index(4) num_free(4)
    //         module(atom) old_index(int_term) old_uniq(int_term) pid new_pid_ext
    //         free_vars(none)
    let uniq = [1u8, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16];

    // Build the payload (everything after the tag byte) first to know the size.
    let mut payload: Vec<u8> = Vec::new();
    // arity = 2
    payload.push(2u8);
    // uniq
    payload.extend_from_slice(&uniq);
    // index = 0
    payload.extend_from_slice(&0u32.to_be_bytes());
    // num_free = 0
    payload.extend_from_slice(&0u32.to_be_bytes());
    // module atom "mymod" as SMALL_ATOM_UTF8_EXT
    payload.extend_from_slice(&make_node_utf8_atom("mymod"));
    // old_index as SMALL_INTEGER_EXT
    payload.extend_from_slice(&[97, 0]);
    // old_uniq as SMALL_INTEGER_EXT
    payload.extend_from_slice(&[97, 0]);
    // pid as NEW_PID_EXT
    payload.push(88); // NEW_PID_EXT
    payload.extend_from_slice(&make_node_utf8_atom("nonode@nohost"));
    payload.extend_from_slice(&0u32.to_be_bytes()); // id
    payload.extend_from_slice(&0u32.to_be_bytes()); // serial
    payload.extend_from_slice(&1u32.to_be_bytes()); // creation

    // size includes the size field itself (4 bytes) + payload
    let size = (4 + payload.len()) as u32;
    let mut v = vec![112]; // NEW_FUN_EXT tag
    v.extend_from_slice(&size.to_be_bytes());
    v.extend_from_slice(&payload);

    let expected_pid = Pid::new(Atom::known("nonode@nohost"), 0, 0, 1);
    let expected = Term::new_fun(NewFun {
        size,
        arity: 2,
        uniq,
        index: 0,
        module: Atom::known("mymod"),
        old_index: 0,
        old_uniq: 0,
        pid: expected_pid,
        free_vars: vec![],
    });
    assert_eq!(decode_with_prefix(&with_prefix(v)).unwrap(), expected);
}

fn new_fun_ext_with_free_vars(num_free: u32, include_vars: bool) -> Vec<u8> {
    let mut payload = Vec::new();
    payload.push(0);
    payload.extend_from_slice(&[0; 16]);
    payload.extend_from_slice(&0u32.to_be_bytes());
    payload.extend_from_slice(&num_free.to_be_bytes());
    if include_vars {
        payload.extend_from_slice(&make_node_utf8_atom("m"));
        payload.extend_from_slice(&[97, 0]);
        payload.extend_from_slice(&[97, 0]);
        payload.push(88);
        payload.extend_from_slice(&make_node_utf8_atom("remote@host"));
        payload.extend_from_slice(&0u32.to_be_bytes());
        payload.extend_from_slice(&0u32.to_be_bytes());
        payload.extend_from_slice(&0u32.to_be_bytes());
        for value in 0..num_free {
            payload.extend_from_slice(&[97, value as u8]);
        }
    }
    let mut bytes = vec![112];
    bytes.extend_from_slice(&((payload.len() + 4) as u32).to_be_bytes());
    bytes.extend_from_slice(&payload);
    bytes
}

#[test]
fn new_fun_ext_accepts_255_free_vars() {
    let decoded = decode_with_prefix(&with_prefix(new_fun_ext_with_free_vars(255, true))).unwrap();
    let Term::NewFun(ref fun) = decoded else {
        panic!("expected a NEW_FUN_EXT");
    };
    assert_eq!(fun.free_vars.len(), 255);
}

#[test]
fn new_fun_ext_rejects_256_free_vars_before_following_fields() {
    assert_eq!(
        decode_with_prefix(&with_prefix(new_fun_ext_with_free_vars(256, false))).unwrap_err(),
        DecodeError::NewFunTooManyFreeVars { declared: 256 }
    );
}

// ---------------------------------------------------------------------------
// AtomCacheRef in node-atom position of an identity term (no attab)
// ---------------------------------------------------------------------------

#[test]
fn pid_ext_node_atom_cache_ref_without_attab_returns_atom_cache_ref_error() {
    // PID_EXT where the node position uses ATOM_CACHE_REF (tag 82) with no
    // attab present. Must surface AtomCacheRef, not UnknownTag(82).
    let mut v = vec![103]; // PID_EXT
    v.push(82); // ATOM_CACHE_REF tag
    v.push(0); // tix byte
    v.extend_from_slice(&5u32.to_be_bytes()); // id
    v.extend_from_slice(&0u32.to_be_bytes()); // serial
    v.push(1u8); // creation
    assert_eq!(
        decode_with_prefix(&with_prefix(v)).unwrap_err(),
        DecodeError::AtomCacheRef
    );
}

#[test]
fn pid_ext_node_atom_cache_ref_without_index_returns_atom_cache_ref_error() {
    // The table check precedes the index read in both cache-ref positions,
    // so a tag byte with no index reports AtomCacheRef from the atom
    // position too instead of Truncated from the failed index read.
    let v = [103, 82]; // PID_EXT whose node position is ATOM_CACHE_REF, no tix
    assert_eq!(
        decode_with_prefix(&with_prefix(v.to_vec())).unwrap_err(),
        DecodeError::AtomCacheRef
    );
}

// ---------------------------------------------------------------------------
// COMPRESSED wrapper
// ---------------------------------------------------------------------------

#[test]
fn compressed_wrapper() {
    // The inner payload is just the tag + data for SMALL_ATOM_UTF8_EXT "hello"
    // (no version prefix -- the compressed wrapper contains a raw term).
    let inner: Vec<u8> = vec![119, 5, b'h', b'e', b'l', b'l', b'o'];

    assert_eq!(
        decode_with_prefix(&with_prefix(compress_raw_term(&inner))).unwrap(),
        Term::Atom(Atom::known("hello"))
    );
}

#[test]
fn compressed_declared_size_mismatch_reports_decompress_error() {
    // A complete zlib body whose declared uncompressed size disagrees with
    // the inflated bytes is a corrupt wrapper (Decompress), not a
    // truncated term body.
    use std::io::Write as _;

    let inner: Vec<u8> = vec![97, 1]; // SMALL_INTEGER_EXT 1: two bytes
    let mut compressed = Vec::new();
    {
        let mut encoder =
            flate2::write::ZlibEncoder::new(&mut compressed, flate2::Compression::default());
        encoder.write_all(&inner).unwrap();
        encoder.finish().unwrap();
    }
    let mut wrapper = vec![80];
    wrapper.extend_from_slice(&1u32.to_be_bytes()); // declared one byte
    wrapper.extend_from_slice(&compressed);
    let err = decode_with_prefix(&with_prefix(wrapper)).unwrap_err();
    assert!(
        matches!(err, DecodeError::Decompress(_)),
        "expected Decompress for the size mismatch, got {err:?}"
    );
}

#[test]
fn compressed_wrapper_preserves_outer_trailing_bytes_for_validation() {
    let mut compressed = compress_raw_term(&[97, 42]);
    compressed.extend_from_slice(&[97, 7]);
    assert_eq!(
        decode_with_prefix(&with_prefix(compressed)).unwrap_err(),
        DecodeError::TrailingBytes(2)
    );
}

#[test]
fn nested_compressed_wrapper_is_rejected() {
    let inner = compress_raw_term(&[97, 42]);
    let outer = compress_raw_term(&inner);
    assert_eq!(
        decode_with_prefix(&with_prefix(outer)).unwrap_err(),
        DecodeError::CompressedNotOuter
    );
}

#[test]
fn compressed_wrapper_inside_a_container_is_rejected() {
    let mut tuple = vec![104, 1];
    tuple.extend_from_slice(&compress_raw_term(&[97, 42]));
    assert_eq!(
        decode_with_prefix(&with_prefix(tuple)).unwrap_err(),
        DecodeError::CompressedNotOuter
    );
}

#[test]
fn compressed_wrapper_requires_the_versioned_entry_point() {
    let bytes = compress_raw_term(&[97, 42]);
    assert_eq!(
        decode_term(&bytes).unwrap_err(),
        DecodeError::CompressedNotOuter
    );
    assert_eq!(
        decode_term_resolving_cache_refs(&bytes, &[Atom::known("resolved")]).unwrap_err(),
        DecodeError::CompressedNotOuter
    );
}

#[test]
fn compressed_inner_trailing_bytes_remain_accepted() {
    // The historical compressed path decodes one inner term and does not
    // require the inflated buffer to end there. Preserve that behavior even
    // though decode_with_prefix still rejects bytes after the outer zlib
    // stream.
    let bytes = compress_raw_term(&[97, 1, 97, 2]);
    assert_eq!(
        decode_with_prefix(&with_prefix(bytes)).unwrap(),
        Term::SmallInteger(1)
    );
}

#[test]
fn compressed_inner_atom_cache_ref_is_not_resolved() {
    let bytes = compress_raw_term(&[82, 0]);
    assert_eq!(
        decode_with_prefix(&with_prefix(bytes)).unwrap_err(),
        DecodeError::AtomCacheRef
    );
}

// ---------------------------------------------------------------------------
// Reject cases
// ---------------------------------------------------------------------------

#[test]
fn reject_atom_cache_ref() {
    // tag 82
    let bytes = with_prefix(vec![82, 0]);
    assert_eq!(
        decode_with_prefix(&bytes).unwrap_err(),
        DecodeError::AtomCacheRef
    );
}

#[test]
fn reject_local_ext() {
    // tag 121
    let bytes = with_prefix(vec![121]);
    assert_eq!(
        decode_with_prefix(&bytes).unwrap_err(),
        DecodeError::LocalExt
    );
}

#[test]
fn reject_fun_ext() {
    // tag 117 (removed FUN_EXT)
    let bytes = with_prefix(vec![117, 0, 0, 0, 0]);
    assert_eq!(
        decode_with_prefix(&bytes).unwrap_err(),
        DecodeError::RemovedFunExt
    );
}

#[test]
fn reject_unknown_tag() {
    // Tag 0 is not assigned.
    let bytes = with_prefix(vec![0]);
    assert_eq!(
        decode_with_prefix(&bytes).unwrap_err(),
        DecodeError::UnknownTag(0)
    );
}

#[test]
fn reject_bad_version_byte() {
    let bytes = vec![130, 97, 1]; // version byte 130 instead of 131
    assert_eq!(
        decode_with_prefix(&bytes).unwrap_err(),
        DecodeError::BadVersionByte(130)
    );
}

// ---------------------------------------------------------------------------
// Truncated input cases
// ---------------------------------------------------------------------------

#[test]
fn truncated_small_integer() {
    // tag 97 with no data byte
    let bytes = with_prefix(vec![97]);
    assert_eq!(
        decode_with_prefix(&bytes).unwrap_err(),
        DecodeError::Truncated
    );
}

#[test]
fn truncated_integer_ext() {
    // tag 98, only 3 bytes of the 4-byte int
    let bytes = with_prefix(vec![98, 0, 0, 1]);
    assert_eq!(
        decode_with_prefix(&bytes).unwrap_err(),
        DecodeError::Truncated
    );
}

#[test]
fn truncated_binary_ext() {
    // tag 109, declares len=10 but only provides 3 bytes
    let mut v = vec![109];
    v.extend_from_slice(&10u32.to_be_bytes());
    v.extend_from_slice(&[1, 2, 3]);
    assert_eq!(
        decode_with_prefix(&with_prefix(v)).unwrap_err(),
        DecodeError::Truncated
    );
}

#[test]
fn truncated_atom_utf8() {
    // tag 118, declares len=5 but provides 2 bytes
    let v = vec![118, 0, 5, b'h', b'i'];
    assert_eq!(
        decode_with_prefix(&with_prefix(v)).unwrap_err(),
        DecodeError::Truncated
    );
}

#[test]
fn truncated_tuple() {
    // SMALL_TUPLE_EXT arity=2, only one element provided
    let v = vec![104, 2, 97, 1]; // missing second element
    assert_eq!(
        decode_with_prefix(&with_prefix(v)).unwrap_err(),
        DecodeError::Truncated
    );
}

#[test]
fn empty_input() {
    assert_eq!(decode_with_prefix(&[]).unwrap_err(), DecodeError::Truncated);
}

// ---------------------------------------------------------------------------
// Multi-byte integer reads
//
// The decoder's read_u16 / read_u32 / read_i32 / read_u64 / read_f64 all go
// through one `read_array::<N>` helper. These pin the two properties that
// helper has to hold: big-endian byte order with the right signedness at the
// extremes of each width, and a Truncated error when fewer than N bytes
// remain (one byte short, the case a per-byte reader would get right by
// accident).
// ---------------------------------------------------------------------------

#[test]
fn integer_ext_boundary_values() {
    // INTEGER_EXT (tag 98) carries a signed 32-bit big-endian value.
    // i32::MIN and -1 are the cases a u32 read without the signed
    // reinterpretation would get wrong.
    for n in [0i32, -1, 1, 255, i32::MIN, i32::MAX] {
        let mut v = vec![98];
        v.extend_from_slice(&n.to_be_bytes());
        assert_eq!(
            decode_with_prefix(&with_prefix(v)).unwrap(),
            Term::Integer(n),
            "INTEGER_EXT {n} did not decode"
        );
    }
}

#[test]
fn small_integer_ext_boundary_values() {
    // SMALL_INTEGER_EXT (tag 97) is an unsigned byte; 255 must not sign-extend.
    for n in [0u8, 1, 127, 128, u8::MAX] {
        assert_eq!(
            decode_with_prefix(&with_prefix(vec![97, n])).unwrap(),
            Term::SmallInteger(n),
            "SMALL_INTEGER_EXT {n} did not decode"
        );
    }
}

#[test]
fn new_float_ext_boundary_values() {
    // NEW_FLOAT_EXT (tag 70) carries the IEEE-754 bit pattern big-endian.
    for f in [
        0.0f64,
        -0.0,
        1.0,
        -1.0,
        f64::MIN,
        f64::MAX,
        f64::MIN_POSITIVE,
    ] {
        let mut v = vec![70];
        v.extend_from_slice(&f.to_be_bytes());
        let decoded = decode_with_prefix(&with_prefix(v)).unwrap();
        let Term::Float(got) = decoded else {
            panic!("NEW_FLOAT_EXT {f} decoded to {decoded:?}");
        };
        assert_eq!(
            f64::from(got).to_bits(),
            f.to_bits(),
            "NEW_FLOAT_EXT {f} did not decode bit-exactly"
        );
    }
}

#[test]
fn truncated_u16_width_read() {
    // ATOM_UTF8_EXT (tag 118) reads a u16 length; one byte of the two.
    assert_eq!(
        decode_with_prefix(&with_prefix(vec![118, 0])).unwrap_err(),
        DecodeError::Truncated
    );
}

#[test]
fn truncated_u32_width_read() {
    // BINARY_EXT (tag 109) reads a u32 length; three bytes of the four.
    assert_eq!(
        decode_with_prefix(&with_prefix(vec![109, 0, 0, 0])).unwrap_err(),
        DecodeError::Truncated
    );
}

#[test]
fn truncated_u64_width_read() {
    // NEW_FLOAT_EXT (tag 70) reads eight bytes; seven of the eight.
    assert_eq!(
        decode_with_prefix(&with_prefix(vec![70, 0, 0, 0, 0, 0, 0, 0])).unwrap_err(),
        DecodeError::Truncated
    );
}

#[test]
fn only_version_byte() {
    // Just the version byte, no term follows.
    let bytes = vec![131];
    assert_eq!(
        decode_with_prefix(&bytes).unwrap_err(),
        DecodeError::Truncated
    );
}

// ---------------------------------------------------------------------------
// decode_term (no prefix)
// ---------------------------------------------------------------------------

#[test]
fn decode_term_returns_remainder() {
    // Two concatenated terms: small_int 1, small_int 2.
    // decode_term should decode the first and return the rest.
    let bytes: Vec<u8> = vec![97, 1, 97, 2];
    let (term, rest) = decode_term(&bytes).unwrap();
    assert_eq!(term, Term::SmallInteger(1));
    assert_eq!(rest, &[97, 2]);
}

#[test]
fn decode_term_empty() {
    assert_eq!(decode_term(&[]).unwrap_err(), DecodeError::Truncated);
}

// ---------------------------------------------------------------------------
// Default-unbounded depth and cleanup
// ---------------------------------------------------------------------------

fn unary_tuple_bytes(depth: usize, leaf: u8) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(depth * 2 + 1);
    for _ in 0..depth {
        bytes.extend_from_slice(&[104, 1]);
    }
    bytes.push(leaf);
    bytes
}

#[test]
fn fifty_thousand_nested_tuples_decode_on_a_128_kib_stack() {
    std::thread::Builder::new()
        .stack_size(128 * 1024)
        .spawn(|| {
            let decoded = decode_with_prefix(&with_prefix(unary_tuple_bytes(50_000, 106))).unwrap();
            drop(decoded);
        })
        .unwrap()
        .join()
        .expect("iterative decoding and cleanup must fit on a 128 KiB stack");
}

#[test]
fn fifty_thousand_deep_malformed_terms_clean_up_on_a_128_kib_stack() {
    std::thread::Builder::new()
        .stack_size(128 * 1024)
        .spawn(|| {
            assert_eq!(
                decode_with_prefix(&with_prefix(unary_tuple_bytes(50_000, 0))).unwrap_err(),
                DecodeError::UnknownTag(0)
            );

            let mut invalid_bits = unary_tuple_bytes(50_000, 77);
            invalid_bits.extend_from_slice(&1u32.to_be_bytes());
            invalid_bits.extend_from_slice(&[0, 0xAB]);
            assert_eq!(
                decode_with_prefix(&with_prefix(invalid_bits)).unwrap_err(),
                DecodeError::InvalidBitCount(0)
            );

            // The outer frame owns a fully materialized deep first sibling
            // when the second sibling fails. Error unwinding must drop that
            // partial result without recursing through the Rust call stack.
            let mut partial = vec![104, 2];
            partial.extend_from_slice(&unary_tuple_bytes(50_000, 106));
            partial.push(0);
            assert_eq!(
                decode_with_prefix(&with_prefix(partial)).unwrap_err(),
                DecodeError::UnknownTag(0)
            );
        })
        .unwrap()
        .join()
        .expect("malformed deep-term cleanup must fit on a 128 KiB stack");
}

fn mixed_nested_bytes(depth: usize, leaf: u8) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(depth * 16 + 1);
    let mut list_tails = 0;
    for index in 0..depth {
        match index % 5 {
            0 => bytes.extend_from_slice(&[104, 1]),
            1 => {
                bytes.extend_from_slice(&[108, 0, 0, 0, 1]);
                list_tails += 1;
            }
            2 => {
                bytes.extend_from_slice(&[116, 0, 0, 0, 1]);
                bytes.extend_from_slice(&[97, (index % 256) as u8]);
            }
            3 => {
                bytes.extend_from_slice(&[67, 0, 0, 0, 1, 0]);
                bytes.extend_from_slice(&[119, 1, b'm']);
                bytes.extend_from_slice(&[119, 1, b'r']);
                bytes.extend_from_slice(&[119, 1, b'f']);
            }
            4 => {
                bytes.push(112);
                bytes.extend_from_slice(&0u32.to_be_bytes());
                bytes.push(0);
                bytes.extend_from_slice(&[0; 16]);
                bytes.extend_from_slice(&0u32.to_be_bytes());
                bytes.extend_from_slice(&1u32.to_be_bytes());
                bytes.extend_from_slice(&[119, 1, b'm']);
                bytes.extend_from_slice(&[97, 0, 97, 0]);
                bytes.push(88);
                bytes.extend_from_slice(&[119, 1, b'n']);
                bytes.extend_from_slice(&0u32.to_be_bytes());
                bytes.extend_from_slice(&0u32.to_be_bytes());
                bytes.extend_from_slice(&0u32.to_be_bytes());
            }
            _ => unreachable!(),
        }
    }
    bytes.push(leaf);
    bytes.extend(std::iter::repeat_n(106, list_tails));
    bytes
}

#[test]
fn fifty_thousand_mixed_containers_decode_on_a_128_kib_stack() {
    std::thread::Builder::new()
        .stack_size(128 * 1024)
        .spawn(|| {
            let decoded =
                decode_with_prefix(&with_prefix(mixed_nested_bytes(50_000, 106))).unwrap();
            drop(decoded);
        })
        .unwrap()
        .join()
        .expect("mixed iterative decoding and cleanup must fit on a 128 KiB stack");
}

#[test]
fn deep_completed_sibling_and_cache_failure_clean_up_iteratively() {
    std::thread::Builder::new()
        .stack_size(128 * 1024)
        .spawn(|| {
            let mut bytes = vec![104, 2];
            bytes.extend_from_slice(&unary_tuple_bytes(50_000, 82));
            bytes.push(0);
            bytes.extend_from_slice(&[82, 1]);
            assert_eq!(
                decode_term_resolving_cache_refs(&bytes, &[Atom::known("cached")]).unwrap_err(),
                DecodeError::InvalidAtomCacheRef { tix: 1 }
            );
        })
        .unwrap()
        .join()
        .expect("late cache failure must clean up a deep completed sibling iteratively");
}

// ---------------------------------------------------------------------------
// Invalid BIT_BINARY_EXT trailing-bits count
// ---------------------------------------------------------------------------

#[test]
fn bit_binary_invalid_bits_zero() {
    // tag 77, len=1, bits=0 (invalid; must be 1..=8), data
    let mut v = vec![77];
    v.extend_from_slice(&1u32.to_be_bytes());
    v.push(0);
    v.push(0xAB);
    assert_eq!(
        decode_with_prefix(&with_prefix(v)).unwrap_err(),
        DecodeError::InvalidBitCount(0),
    );
}

#[test]
fn bit_binary_invalid_bits_nine() {
    let mut v = vec![77];
    v.extend_from_slice(&1u32.to_be_bytes());
    v.push(9);
    v.push(0xAB);
    assert_eq!(
        decode_with_prefix(&with_prefix(v)).unwrap_err(),
        DecodeError::InvalidBitCount(9),
    );
}

// ---------------------------------------------------------------------------
// Trailing bytes after decode_with_prefix
// ---------------------------------------------------------------------------

#[test]
fn decode_with_prefix_rejects_trailing_bytes() {
    // Two concatenated terms with the version prefix: standalone form
    // expects exactly one term + EOF.
    let bytes: Vec<u8> = vec![131, 97, 1, 97, 2];
    assert_eq!(
        decode_with_prefix(&bytes).unwrap_err(),
        DecodeError::TrailingBytes(2),
    );
}

#[test]
fn decode_with_prefix_accepts_no_trailing() {
    let bytes: Vec<u8> = vec![131, 97, 1];
    assert_eq!(decode_with_prefix(&bytes).unwrap(), Term::SmallInteger(1));
}

// ---------------------------------------------------------------------------
// BigInt sign byte: OTP treats any non-zero byte as negative
// ---------------------------------------------------------------------------

#[test]
fn bigint_sign_byte_nonzero_decodes_as_negative() {
    // OTP reads the sign as raw int8 and treats any non-zero value as
    // negative (external.c: neg = get_int8(ep); no further validation).
    // Sign byte 2 must decode to Sign::Negative, not an error.
    let bytes = with_prefix(vec![110, 1, 2, 0xFF]);
    assert_eq!(
        decode_with_prefix(&bytes).unwrap(),
        Term::BigInt(BigInt {
            sign: Sign::Negative,
            digits: vec![0xFF],
        }),
    );
}

// ---------------------------------------------------------------------------
// COMPRESSED wrapper edge cases
// ---------------------------------------------------------------------------

#[test]
fn compressed_headerless_garbage_is_decompress_error() {
    // COMPRESSED tag with bytes that are not a zlib stream at all (the
    // header check fails before any inflation). The error must be
    // Decompress, not a generic Truncated.
    let mut v = vec![80];
    v.extend_from_slice(&5u32.to_be_bytes()); // declared uncompressed_size = 5
    // These bytes are not a valid zlib stream.
    v.extend_from_slice(&[0xDE, 0xAD, 0xBE, 0xEF, 0x00]);
    let err = decode_with_prefix(&with_prefix(v)).unwrap_err();
    assert!(
        matches!(err, DecodeError::Decompress(_)),
        "expected Decompress (zlib header check fails on these bytes), got {:?}",
        err
    );
}

#[test]
fn compressed_corrupt_zlib_stream() {
    // Pure garbage bytes that are definitely not a valid zlib stream should
    // produce Decompress, not Truncated.
    let mut v = vec![80];
    v.extend_from_slice(&3u32.to_be_bytes()); // declared size = 3
    // Non-zlib garbage: valid zlib headers start with 0x78 (CMF byte).
    // Starting with 0xFF means the header check fails immediately.
    v.extend_from_slice(&[0xFF, 0xFE, 0xFD, 0xFC, 0xFB]);
    assert!(matches!(
        decode_with_prefix(&with_prefix(v)).unwrap_err(),
        DecodeError::Decompress(_)
    ));
}

#[test]
fn compressed_size_exceeds_cap() {
    // COMPRESSED with declared uncompressed_size > 32 MiB.
    const OVER_CAP: u32 = 32 * 1024 * 1024 + 1;
    let mut v = vec![80];
    v.extend_from_slice(&OVER_CAP.to_be_bytes());
    v.extend_from_slice(&[0x00]); // minimal placeholder
    assert_eq!(
        decode_with_prefix(&with_prefix(v)).unwrap_err(),
        DecodeError::CompressedTooLarge,
    );
}

#[test]
fn compressed_size_at_cap_with_tiny_stream_fails_exact_size_check() {
    // A maximum in-policy declaration must not surface as CompressedTooLarge
    // or Truncated. This tiny valid stream inflates to one byte, so the
    // size-mismatch path reports Decompress. The fixture observes the
    // returned error only; it does not measure allocation behaviour.
    use std::io::Write as _;

    let mut compressed = Vec::new();
    {
        let mut enc =
            flate2::write::ZlibEncoder::new(&mut compressed, flate2::Compression::default());
        enc.write_all(&[97]).unwrap();
        enc.finish().unwrap();
    }

    let mut v = vec![80];
    v.extend_from_slice(&(32_u32 * 1024 * 1024).to_be_bytes());
    v.extend_from_slice(&compressed);
    // The inflated byte count disagrees with the declared size: a corrupt
    // wrapper reports Decompress, not a truncated term body.
    assert!(matches!(
        decode_with_prefix(&with_prefix(v)).unwrap_err(),
        DecodeError::Decompress(_)
    ),);
}

#[test]
fn compressed_declared_size_larger_than_inflated() {
    // Build a valid zlib stream for a small term, but lie about the
    // uncompressed size (declare more than what inflates).
    use std::io::Write as _;

    let inner: Vec<u8> = vec![119, 2, b'o', b'k']; // SMALL_ATOM_UTF8_EXT "ok"
    let mut compressed: Vec<u8> = Vec::new();
    {
        let mut enc =
            flate2::write::ZlibEncoder::new(&mut compressed, flate2::Compression::default());
        enc.write_all(&inner).unwrap();
        enc.finish().unwrap();
    }

    // Claim uncompressed_size = 1000 but actual inflated is 4.
    let mut v = vec![80];
    v.extend_from_slice(&1000u32.to_be_bytes());
    v.extend_from_slice(&compressed);

    // The inflated byte count disagrees with the declared size: a corrupt
    // wrapper reports Decompress, not a truncated term body.
    assert!(matches!(
        decode_with_prefix(&with_prefix(v)).unwrap_err(),
        DecodeError::Decompress(_)
    ));
}

#[test]
fn compressed_declared_size_smaller_than_inflated_is_rejected() {
    let bytes = compress_raw_term(&vec![97; 1024 * 1024]);
    let mut undersized = bytes;
    undersized[1..5].copy_from_slice(&1u32.to_be_bytes());
    assert!(matches!(
        decode_with_prefix(&with_prefix(undersized)).unwrap_err(),
        DecodeError::Decompress(_)
    ));
}

// ---------------------------------------------------------------------------
// BIT_BINARY_EXT zero-length payload (rejected since OTP 29.0.5)
// ---------------------------------------------------------------------------

#[test]
fn bit_binary_zero_length_rejected() {
    // Since OTP 29.0.5 (`dc1bf9344c`) a zero-byte BIT_BINARY_EXT is
    // rejected; the empty bitstring is always encoded as BINARY_EXT
    // (tag 109). The canonical rejection fixture is
    // `<<131,77,0,0,0,0,0>>` (tag 77, len=0, bits=0).
    let mut v = vec![77];
    v.extend_from_slice(&0u32.to_be_bytes()); // len = 0
    v.push(0); // bits_in_last_byte = 0
    let err = decode_with_prefix(&with_prefix(v)).unwrap_err();
    assert_eq!(err, DecodeError::InvalidBitCount(0));
    assert_eq!(
        err.to_string(),
        "BIT_BINARY_EXT payload was empty or trailing-bits count 0 is outside 1..=8"
    );

    // A zero-byte payload is rejected regardless of the bits field.
    let mut v = vec![77];
    v.extend_from_slice(&0u32.to_be_bytes()); // len = 0
    v.push(5); // bits_in_last_byte = 5
    assert_eq!(
        decode_with_prefix(&with_prefix(v)).unwrap_err(),
        DecodeError::InvalidBitCount(5),
    );
}

// ---------------------------------------------------------------------------
// NEW_FUN_EXT creator PID at its wire position
// ---------------------------------------------------------------------------

#[test]
fn new_fun_ext_creator_pid_with_nonzero_creation_decodes() {
    // Pins that the creator PID is read through the typed pid reader at
    // its wire position, before any free-var frames open, and that a
    // non-zero creation decodes.
    let uniq = [1u8; 16];
    let mut payload: Vec<u8> = Vec::new();
    payload.push(2u8); // arity
    payload.extend_from_slice(&uniq);
    payload.extend_from_slice(&0u32.to_be_bytes()); // index
    payload.extend_from_slice(&0u32.to_be_bytes()); // num_free
    payload.extend_from_slice(&[119, 5, b'm', b'y', b'm', b'o', b'd']); // module atom
    payload.extend_from_slice(&[97, 0]); // old_index SMALL_INT
    payload.extend_from_slice(&[97, 0]); // old_uniq SMALL_INT
    payload.push(88); // NEW_PID_EXT
    payload.extend_from_slice(&[119, 13]); // SMALL_ATOM_UTF8_EXT node "nonode@nohost"
    payload.extend_from_slice(b"nonode@nohost");
    payload.extend_from_slice(&0u32.to_be_bytes()); // id
    payload.extend_from_slice(&0u32.to_be_bytes()); // serial
    payload.extend_from_slice(&1u32.to_be_bytes()); // creation (non-zero)
    let size = (4 + payload.len()) as u32;
    let mut v = vec![112];
    v.extend_from_slice(&size.to_be_bytes());
    v.extend_from_slice(&payload);
    let result = decode_with_prefix(&with_prefix(v));
    assert!(result.is_ok(), "decode failed: {:?}", result);
}

// ---------------------------------------------------------------------------
// encode_term direct call (no version prefix, appends to existing buffer)
// ---------------------------------------------------------------------------

#[test]
fn encode_term_appends_to_existing_buffer() {
    use erly_etf::encode_term;
    let mut buf = vec![0xAB, 0xCD]; // pre-existing content
    let term = Term::SmallInteger(7);
    encode_term(&term, &mut buf);
    // Buffer now has [0xAB, 0xCD, 97 (SMALL_INTEGER_EXT), 7]
    assert_eq!(buf, vec![0xAB, 0xCD, 97, 7]);
    // decode_term on the appended slice should recover the term.
    let (decoded, rest) = decode_term(&buf[2..]).unwrap();
    assert_eq!(decoded, Term::SmallInteger(7));
    assert!(rest.is_empty());
}

// ---------------------------------------------------------------------------
// Chained encode_term + decode_term
// ---------------------------------------------------------------------------

#[test]
fn encode_term_chained_three_terms() {
    use erly_etf::encode_term;
    let terms = [
        Term::Atom("ok".parse().unwrap()),
        Term::Integer(256),
        Term::Nil,
    ];
    let mut buf = Vec::new();
    for t in &terms {
        encode_term(t, &mut buf);
    }
    // Decode all three in sequence.
    let (t1, rest) = decode_term(&buf).unwrap();
    let (t2, rest) = decode_term(rest).unwrap();
    let (t3, rest) = decode_term(rest).unwrap();
    assert!(rest.is_empty(), "unexpected trailing bytes");
    assert_eq!(t1, terms[0]);
    assert_eq!(t2, terms[1]);
    assert_eq!(t3, terms[2]);
}

// ---------------------------------------------------------------------------
// Native records
// ---------------------------------------------------------------------------

#[test]
fn record_ext_decodes_private_record() {
    let bytes = with_prefix(vec![
        67, // RECORD_EXT
        0, 0, 0, 2, // field count
        0, // private
        119, 3, b'f', b'o', b'o', // module
        119, 5, b'p', b'o', b'i', b'n', b't', // name
        119, 1, b'x', // field name
        119, 1, b'y', // field name
        97, 10, // x value
        97, 20, // y value
    ]);
    assert_eq!(
        decode_with_prefix(&bytes).unwrap(),
        Term::native_record(NativeRecord {
            module: Atom::known("foo"),
            name: Atom::known("point"),
            is_exported: false,
            fields: vec![
                (Atom::known("x"), Term::SmallInteger(10)),
                (Atom::known("y"), Term::SmallInteger(20)),
            ],
        })
    );
}

#[test]
fn record_ext_decodes_exported_empty_record() {
    let bytes = with_prefix(vec![
        67, // RECORD_EXT
        0, 0, 0, 0, // field count
        1, // exported
        119, 3, b'f', b'o', b'o', // module
        119, 5, b'e', b'm', b'p', b't', b'y', // name
    ]);
    assert_eq!(
        decode_with_prefix(&bytes).unwrap(),
        Term::native_record(NativeRecord {
            module: Atom::known("foo"),
            name: Atom::known("empty"),
            is_exported: true,
            fields: vec![],
        })
    );
}

#[test]
fn record_ext_rejects_reserved_flags() {
    let bytes = with_prefix(vec![
        67, // RECORD_EXT
        0, 0, 0, 0, // field count
        2, // invalid flags
        119, 3, b'f', b'o', b'o', // module
        119, 5, b'e', b'm', b'p', b't', b'y', // name
    ]);
    assert_eq!(
        decode_with_prefix(&bytes),
        Err(DecodeError::InvalidRecordFlags(2))
    );
}

// ---------------------------------------------------------------------------
// BitBinary::new rejects non-zero bits_in_last_byte for an empty buffer
// ---------------------------------------------------------------------------

#[test]
fn bit_binary_new_rejects_nonzero_bits_for_empty_buffer() {
    // bits_in_last_byte must be exactly 0 when bytes is empty.
    // Values 1..=8 are valid only for non-empty buffers.
    assert!(
        erly_etf::BitBinary::new(vec![], 4).is_err(),
        "BitBinary::new([], 4) must be rejected"
    );
    assert!(
        erly_etf::BitBinary::new(vec![], 8).is_err(),
        "BitBinary::new([], 8) must be rejected"
    );
    // bits_in_last_byte == 0 with empty buffer is the empty bitstring.
    assert!(
        erly_etf::BitBinary::new(vec![], 0).is_ok(),
        "BitBinary::new([], 0) must be accepted"
    );
}

#[test]
fn bit_binary_ext_rejects_nonzero_bits_for_empty_payload() {
    // Decoder: BIT_BINARY_EXT with len=0 and bits=1 must be rejected.
    // Since OTP 29.0.5 any zero-byte BIT_BINARY_EXT is rejected
    // regardless of the bits field (see `bit_binary_zero_length_rejected`).
    let mut v = vec![77]; // BIT_BINARY_EXT
    v.extend_from_slice(&0u32.to_be_bytes()); // len = 0
    v.push(1); // bits_in_last_byte = 1 (invalid for empty)
    assert_eq!(
        decode_with_prefix(&with_prefix(v)).unwrap_err(),
        DecodeError::InvalidBitCount(1),
    );
}

// ---------------------------------------------------------------------------
// LARGE_TUPLE_EXT arity cap (rejected since OTP 29.0.5)
// ---------------------------------------------------------------------------

#[test]
fn large_tuple_ext_arity_over_cap_rejected() {
    // OTP `ERTS_MAX_TUPLE_SIZE` = (1 << 24) - 1 = 16777215. Since OTP
    // 29.0.5 (`c5210b42a9`) an arity above this is rejected. Tag 105
    // (LARGE_TUPLE_EXT) + 4-byte big-endian arity 16777216 (0x01000000).
    const CAP: u32 = (1 << 24) - 1;
    let mut v = vec![105]; // LARGE_TUPLE_EXT
    v.extend_from_slice(&(CAP + 1).to_be_bytes()); // arity one over the cap
    assert_eq!(
        decode_with_prefix(&with_prefix(v)).unwrap_err(),
        DecodeError::TupleArityTooLarge {
            declared: CAP + 1,
            cap: CAP,
        },
    );
}

// ---------------------------------------------------------------------------
// NewFun OldIndex / OldUniq encode the full i32 range (SMALL_INTEGER_EXT for
// 0..=255, INTEGER_EXT for the rest -- matches OTP's encode_small path and
// the decoder accepts either tag).
// ---------------------------------------------------------------------------

#[test]
fn encode_new_fun_old_index_above_255_round_trips_via_integer_ext() {
    use erly_etf::{NewFun, decode_with_prefix, encode_with_prefix};
    use erly_symbols::Pid;
    let pid = Pid::new(Atom::known("nonode@nohost"), 0, 0, 1);
    // NEW_FUN_EXT wire layout before the legacy fields: prefix(1)
    // tag(1) size(4) arity(1) uniq(16) index(4) num_free(4), then the
    // module atom "m" as SMALL_ATOM_UTF8_EXT (3 bytes), so the
    // old_index tag byte sits at offset 34.
    const OLD_INDEX_TAG: usize = 34;
    let fun = |old_index| NewFun {
        size: 0,
        arity: 0,
        uniq: [0u8; 16],
        index: 0,
        module: Atom::known("m"),
        old_index,
        old_uniq: 41_838_893,
        pid: pid.clone(),
        free_vars: vec![],
    };
    // 0..=255 encodes as SMALL_INTEGER_EXT (97)...
    assert_eq!(
        encode_with_prefix(&Term::new_fun(fun(0)))[OLD_INDEX_TAG],
        97
    );
    assert_eq!(
        encode_with_prefix(&Term::new_fun(fun(255)))[OLD_INDEX_TAG],
        97
    );
    // ...everything else as INTEGER_EXT (98).
    let bytes = encode_with_prefix(&Term::new_fun(fun(256)));
    assert_eq!(bytes[OLD_INDEX_TAG], 98);
    let decoded = decode_with_prefix(&bytes).expect("round-trip");
    match &decoded {
        Term::NewFun(d) => {
            assert_eq!(d.old_index, 256);
            assert_eq!(d.old_uniq, 41_838_893);
        }
        other => panic!("expected NewFun, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// A non-Pid term in the NewFun creator position is rejected
// ---------------------------------------------------------------------------

#[test]
fn new_fun_ext_non_pid_in_pid_position() {
    // Build a NEW_FUN_EXT where the Pid position contains NIL_EXT (tag 106)
    // instead of a PID term. The decoder must reject this with
    // DecodeError::NewFunPidExpected, not DecodeError::UnknownTag.
    let uniq = [0u8; 16];
    let mut payload: Vec<u8> = Vec::new();
    payload.push(0u8); // arity
    payload.extend_from_slice(&uniq);
    payload.extend_from_slice(&0u32.to_be_bytes()); // index
    payload.extend_from_slice(&0u32.to_be_bytes()); // num_free
    payload.extend_from_slice(&[119, 1, b'm']); // module atom "m"
    payload.extend_from_slice(&[97, 0]); // old_index
    payload.extend_from_slice(&[97, 0]); // old_uniq
    payload.push(106); // NIL_EXT (tag 106) in Pid position -- not a Pid
    let size = (4 + payload.len()) as u32;
    let mut v = vec![112]; // NEW_FUN_EXT tag
    v.extend_from_slice(&size.to_be_bytes());
    v.extend_from_slice(&payload);
    let err = decode_with_prefix(&with_prefix(v)).unwrap_err();
    assert_eq!(
        err,
        DecodeError::NewFunPidExpected { observed_tag: 106 },
        "expected NewFunPidExpected(106) for NIL_EXT in Pid position, got {err:?}"
    );
}

#[test]
fn new_fun_ext_creator_tuple_header_without_child_is_pid_type_error() {
    // A creator position holding a SMALL_TUPLE_EXT tag with no child is a
    // non-pid creator. The typed pid reader rejects it before any frame
    // opens, so the tree decoder reports NewFunPidExpected instead of
    // decoding the tuple shape and hitting Truncated for its missing
    // child.
    let uniq = [0u8; 16];
    let mut payload: Vec<u8> = Vec::new();
    payload.push(0u8); // arity
    payload.extend_from_slice(&uniq);
    payload.extend_from_slice(&0u32.to_be_bytes()); // index
    payload.extend_from_slice(&0u32.to_be_bytes()); // num_free
    payload.extend_from_slice(&[119, 1, b'm']); // module atom "m"
    payload.extend_from_slice(&[97, 0]); // old_index
    payload.extend_from_slice(&[97, 0]); // old_uniq
    payload.push(104); // SMALL_TUPLE_EXT tag in Pid position, no child follows
    let size = (4 + payload.len()) as u32;
    let mut v = vec![112]; // NEW_FUN_EXT tag
    v.extend_from_slice(&size.to_be_bytes());
    v.extend_from_slice(&payload);
    let err = decode_with_prefix(&with_prefix(v)).unwrap_err();
    assert_eq!(
        err,
        DecodeError::NewFunPidExpected { observed_tag: 104 },
        "expected NewFunPidExpected(104) for a tuple header in Pid position, got {err:?}"
    );
    assert_eq!(
        err.to_string(),
        "NEW_FUN_EXT Pid position expected a Pid tag (103 PID_EXT or 88 NEW_PID_EXT), got tag 104"
    );
}

// ---------------------------------------------------------------------------
// decode_term error surface (no prefix)
//
// The error paths through `decode_term` are shared with `decode_with_prefix`
// (whose coverage is exhaustive above). These tests pin the entry-point
// behaviour itself: a tag byte with no payload surfaces Truncated, an
// unrecognised tag surfaces UnknownTag. The trailing-byte contract is
// covered by `decode_term_returns_remainder` above.
// ---------------------------------------------------------------------------

#[test]
fn decode_term_truncated_after_tag() {
    // SMALL_INTEGER_EXT (tag 97) requires one payload byte; provide only
    // the tag. decode_term must surface Truncated, not UnknownTag.
    assert_eq!(decode_term(&[97]).unwrap_err(), DecodeError::Truncated);
}

#[test]
fn decode_term_unknown_tag() {
    // Tag 0 is unassigned by the ETF spec.
    assert_eq!(decode_term(&[0]).unwrap_err(), DecodeError::UnknownTag(0));
}

// ---------------------------------------------------------------------------
// decode_term_resolving_cache_refs
//
// `ATOM_CACHE_REF` (tag 82) at the top level is resolved against the
// provided per-message attab. Out-of-range indices surface as
// InvalidAtomCacheRef { tix } -- distinct from the AtomCacheRef error
// returned when no attab is provided (decode_with_prefix path).
// ---------------------------------------------------------------------------

#[test]
fn decode_term_resolving_cache_refs_valid_resolution() {
    // attab has two atoms; encode a top-level ATOM_CACHE_REF for each
    // index and confirm it resolves to the expected concrete Atom.
    let foo = Atom::known("foo");
    let bar = Atom::known("bar");
    let attab = [foo.clone(), bar.clone()];

    let (term0, rest0) = decode_term_resolving_cache_refs(&[82, 0], &attab).unwrap();
    assert_eq!(term0, Term::Atom(foo));
    assert!(rest0.is_empty());

    let (term1, rest1) = decode_term_resolving_cache_refs(&[82, 1], &attab).unwrap();
    assert_eq!(term1, Term::Atom(bar));
    assert!(rest1.is_empty());
}

#[test]
fn decode_term_resolving_cache_refs_tix_out_of_range() {
    // attab has two entries (valid indices 0 and 1). Index 2 (== len) and
    // index 3 (> len) must both surface InvalidAtomCacheRef { tix }.
    let attab = [Atom::known("a"), Atom::known("b")];

    assert_eq!(
        decode_term_resolving_cache_refs(&[82, 2], &attab).unwrap_err(),
        DecodeError::InvalidAtomCacheRef { tix: 2 }
    );
    assert_eq!(
        decode_term_resolving_cache_refs(&[82, 3], &attab).unwrap_err(),
        DecodeError::InvalidAtomCacheRef { tix: 3 }
    );
}

#[test]
fn decode_term_resolving_cache_refs_empty_attab() {
    // An empty attab still resolves through the same path: any tix is
    // out of range, including tix=0. The error shape is identical to
    // the populated-attab out-of-range case -- distinct from the no-attab
    // (decode_with_prefix) path which surfaces DecodeError::AtomCacheRef.
    let attab: [Atom; 0] = [];
    assert_eq!(
        decode_term_resolving_cache_refs(&[82, 0], &attab).unwrap_err(),
        DecodeError::InvalidAtomCacheRef { tix: 0 }
    );
}

#[test]
fn compound_children_resolve_cache_refs_in_wire_order() {
    let attab = [Atom::known("available")];

    // LIST_EXT reads its element before its tail.
    let mut list = vec![108];
    list.extend_from_slice(&1u32.to_be_bytes());
    list.extend_from_slice(&[82, 1]);
    list.extend_from_slice(&[82, 2]);
    assert_eq!(
        decode_term_resolving_cache_refs(&list, &attab).unwrap_err(),
        DecodeError::InvalidAtomCacheRef { tix: 1 }
    );

    // MAP_EXT reads a key before its value.
    let mut map = vec![116];
    map.extend_from_slice(&1u32.to_be_bytes());
    map.extend_from_slice(&[82, 1]);
    map.extend_from_slice(&[82, 2]);
    assert_eq!(
        decode_term_resolving_cache_refs(&map, &attab).unwrap_err(),
        DecodeError::InvalidAtomCacheRef { tix: 1 }
    );

    // RECORD_EXT reads every field-name atom before its first value.
    let mut record = vec![67];
    record.extend_from_slice(&2u32.to_be_bytes());
    record.extend_from_slice(&[0, 82, 0, 82, 0]); // flags, module, name
    record.extend_from_slice(&[82, 0, 82, 1]); // field names
    record.extend_from_slice(&[82, 2, 82, 3]); // values
    assert_eq!(
        decode_term_resolving_cache_refs(&record, &attab).unwrap_err(),
        DecodeError::InvalidAtomCacheRef { tix: 1 }
    );
}

#[test]
fn decode_term_rejects_duplicate_keys_in_complete_map() {
    for duplicate in [&[97, 1][..], &[98, 0, 0, 0, 1]] {
        let map = [&[116, 0, 0, 0, 2, 97, 1, 97, 10][..], duplicate, &[97, 20]].concat();
        assert_eq!(decode_term(&map).unwrap_err(), DecodeError::DuplicateMapKey);
    }
}

#[test]
fn map_ext_accepts_distinct_closures_sharing_legacy_fields() {
    // Two closures are distinct map keys when their fun-table identity
    // (module, index, arity, uniq) differs, even when the legacy
    // `old_index`/`old_uniq` spellings coincide: identity, not the
    // legacy ordering fields, decides duplicates. Same module and index,
    // same legacy fields, one `uniq` byte apart.
    let closure = |uniq0: u8| {
        let mut payload = Vec::new();
        payload.push(0); // arity
        payload.push(uniq0);
        payload.extend_from_slice(&[0; 15]); // rest of uniq
        payload.extend_from_slice(&0u32.to_be_bytes()); // index
        payload.extend_from_slice(&0u32.to_be_bytes()); // num_free
        payload.extend_from_slice(&make_node_utf8_atom("m")); // module
        payload.extend_from_slice(&[97, 0]); // old_index
        payload.extend_from_slice(&[97, 0]); // old_uniq
        payload.push(88); // NEW_PID_EXT creator
        payload.extend_from_slice(&make_node_utf8_atom("remote@host"));
        payload.extend_from_slice(&[0; 12]); // id, serial, creation
        let mut bytes = vec![112];
        bytes.extend_from_slice(&((payload.len() + 4) as u32).to_be_bytes());
        bytes.extend_from_slice(&payload);
        bytes
    };
    let mut map = vec![116];
    map.extend_from_slice(&34u32.to_be_bytes());
    for key in 0..32u8 {
        map.extend_from_slice(&[97, key]); // SMALL_INTEGER_EXT key
        map.push(106); // nil value
    }
    for uniq0 in [0xAA, 0xBB] {
        map.extend_from_slice(&closure(uniq0));
        map.push(106); // nil value
    }
    let decoded =
        decode_with_prefix(&with_prefix(map)).expect("distinct closures are distinct keys");
    let Term::Map(ref pairs) = decoded else {
        panic!("expected a map: {decoded:?}");
    };
    assert_eq!(pairs.len(), 34);
}

#[test]
fn map_ext_rejects_flatmap_closures_sharing_legacy_fields() {
    // A `<= 32`-key wire map is a flatmap, whose duplicate-key admission
    // sorts by the exact term order and rejects ordering-equal keys
    // (`erts_validate_and_sort_flatmap`, `erts_cmp_flatmap_keys`): two
    // closures sharing module, index, and the legacy
    // `old_index`/`old_uniq` are ordering-equal even though their `uniq`
    // bytes differ, so pinned OTP's `binary_to_term` rejects the map
    // (live oracle: badarg on OTP 29.1.2).
    let closure = |uniq0: u8| {
        let mut payload = Vec::new();
        payload.push(0); // arity
        payload.push(uniq0);
        payload.extend_from_slice(&[0; 15]); // rest of uniq
        payload.extend_from_slice(&0u32.to_be_bytes()); // index
        payload.extend_from_slice(&0u32.to_be_bytes()); // num_free
        payload.extend_from_slice(&make_node_utf8_atom("m")); // module
        payload.extend_from_slice(&[97, 0]); // old_index
        payload.extend_from_slice(&[97, 0]); // old_uniq
        payload.push(88); // NEW_PID_EXT creator
        payload.extend_from_slice(&make_node_utf8_atom("remote@host"));
        payload.extend_from_slice(&[0; 12]); // id, serial, creation
        let mut bytes = vec![112];
        bytes.extend_from_slice(&((payload.len() + 4) as u32).to_be_bytes());
        bytes.extend_from_slice(&payload);
        bytes
    };
    let map = [
        vec![131, 116, 0, 0, 0, 2],
        closure(0xAA),
        vec![106],
        closure(0xBB),
        vec![106],
    ]
    .concat();
    assert_eq!(
        decode_with_prefix(&map),
        Err(DecodeError::DuplicateMapKey),
        "flatmap wire admission rejects ordering-equal keys"
    );
}

// OTP 29.1.2 `term_to_binary(erlang:process_info(self(),
// [{dictionary, OuterBig}]))` reply bytes, where OuterBig is a
// 34-entry map keyed by two 34-entry closure maps (M1 and M2 hold
// the same key/value pairs with the two closure pairs inserted in
// opposite order; the closures share module, index, and legacy
// fields and differ in one `uniq` byte). The node keeps both map
// keys (outer map_size=34): hash-order tree walks of the two inner
// hashmaps differ, so the pair sequences on the wire differ and the
// maps are distinct keys. Duplicate admission must not untangle the
// wire pair order of hashmaps.
const OTP_NESTED_HASHMAP_REPLY_ETF: &str = "836c0000000168026802770a64696374696f6e617279740000002261de61de61da61da61dd61dd74000000226116617a611a617e611b617f610061646105616961156179611e61826110617461036167610e61726118617c61116175610b616f6106616a61146178700000005501d98e74a4d2dfff56ca0e998ad715e0500000000000000001770872385f70726f626561006206cc73a558770d6e6f6e6f6465406e6f686f73740000000000000000000000006e08017ceeffffffffff076101700000005501d88e74a4d2dfff56ca0e998ad715e0500000000000000001770872385f70726f626561006206cc73a558770d6e6f6e6f6465406e6f686f73740000000000000000000000006e08017ceeffffffffff076102611c61806119617d61016165610f61736109616d6117617b610a616e6108616c611f61836107616b61026166610d6171611d618161136177610c6170610461686112617677066d61726b657261d961d961ce61ce61d261d261e761e761d661d661c861c861df61df61e161e161cd61cd61d061d061e361e361e461e461d861d861db61db61e061e061d161d161cb61cb61dc61dc61d761d761e561e561cc61cc61e661e661c961c961ca61ca61d461d474000000226116617a611a617e611b617f610061646105616961156179611e61826110617461036167610e61726118617c61116175610b616f6106616a61146178700000005501d88e74a4d2dfff56ca0e998ad715e0500000000000000001770872385f70726f626561006206cc73a558770d6e6f6e6f6465406e6f686f73740000000000000000000000006e08017ceeffffffffff076102700000005501d98e74a4d2dfff56ca0e998ad715e0500000000000000001770872385f70726f626561006206cc73a558770d6e6f6e6f6465406e6f686f73740000000000000000000000006e08017ceeffffffffff076101611c61806119617d61016165610f61736109616d6117617b610a616e6108616c611f61836107616b61026166610d6171611d618161136177610c6170610461686112617677066d61726b657261d561d561cf61cf61d361d361e261e277066d61726b65726a";

// The fun-table-seeded variant: before building OuterBig, the
// node's fun table was seeded with funs of the same
// `(module, index, arity, uniq)` identity but legacy
// `old_index`/`old_uniq` re-spelled to `0`/`16#0DD0`, so the echoed
// funs carry legacy spellings that differ from standalone request
// bytes while still colliding in the node's hashmap hash. The
// outer map still keeps 34 keys.
const OTP_SEEDED_NESTED_HASHMAP_REPLY_ETF: &str = "8368026802770a64696374696f6e617279740000002261de61de61da61da61dd61dd74000000226116617a611a617e611b617f610061646105616961156179611e61826110617461036167610e61726118617c61116175610b616f6106616a61146178611c61806119617d61016165610f61736109616d6117617b610a616e6108616c611f61836107616b61026166610d6171611d618161136177610c6170700000005501d98e74a4d2dfff56ca0e998ad715e0500000000000000001770872385f70726f626561006200000dd058770d6e6f6e6f6465406e6f686f73740000000000000000000000006e08017ceeffffffffff076101700000005501d88e74a4d2dfff56ca0e998ad715e0500000000000000001770872385f70726f626561006200000dd058770d6e6f6e6f6465406e6f686f73740000000000000000000000006e08017ceeffffffffff0761026104616861126176610261d961d961ce61ce61d261d261e761e761d661d661c861c861df61df61e161e161cd61cd61d061d061e361e361e461e461d861d861db61db74000000226116617a611a617e611b617f610061646105616961156179611e61826110617461036167610e61726118617c61116175610b616f6106616a61146178611c61806119617d61016165610f61736109616d6117617b610a616e6108616c611f61836107616b61026166610d6171611d618161136177610c6170700000005501d88e74a4d2dfff56ca0e998ad715e0500000000000000001770872385f70726f626561006200000dd058770d6e6f6e6f6465406e6f686f73740000000000000000000000006e08017ceeffffffffff076102700000005501d98e74a4d2dfff56ca0e998ad715e0500000000000000001770872385f70726f626561006200000dd058770d6e6f6e6f6465406e6f686f73740000000000000000000000006e08017ceeffffffffff0761016104616861126176610161e061e061d161d161cb61cb61dc61dc61d761d761e561e561cc61cc61e661e661c961c961ca61ca61d461d461d561d561cf61cf61d361d361e261e277066d61726b6572";

fn decode_reply_etf(hex: &str) -> Term {
    let bytes: Vec<u8> = (0..hex.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).expect("valid fixture hex"))
        .collect();
    decode_with_prefix(&bytes).expect("the OTP-emitted reply must decode")
}

fn reply_outer_map(reply: &Term) -> &[(Term, Term)] {
    // The witness replies are `{{dictionary, OuterMap}, marker}` (the
    // `{dictionary, Key}` selector form); the list-form selector wraps
    // the same 2-tuple in a one-element proplist.
    // Tuple form: the reply itself is the `{key, value}` entry.
    let entry = match reply {
        Term::List { elements, .. } => &elements[0],
        Term::Tuple(_) => reply,
        other => panic!("reply is a process_info reply: {other:?}"),
    };
    let Term::Tuple(fields) = entry else {
        panic!("reply entry is a 2-tuple: {reply:?}");
    };
    let Term::Tuple(key) = &fields[0] else {
        panic!("reply key is the dictionary-key tuple: {reply:?}");
    };
    let Term::Map(outer) = &key[1] else {
        panic!("the dictionary key is the outer map: {reply:?}");
    };
    outer
}

#[test]
fn map_ext_accepts_otp_emitted_nested_hashmap_reply() {
    let reply = decode_reply_etf(OTP_NESTED_HASHMAP_REPLY_ETF);
    let outer = reply_outer_map(&reply);
    assert_eq!(outer.len(), 34, "the outer map keeps both closure maps");
    let map_keys = outer
        .iter()
        .filter(|(k, _)| matches!(k, Term::Map(_)))
        .count();
    assert_eq!(map_keys, 2, "both closure maps are keys");
}

#[test]
fn map_ext_accepts_otp_emitted_seeded_nested_hashmap_reply() {
    let reply = decode_reply_etf(OTP_SEEDED_NESTED_HASHMAP_REPLY_ETF);
    let outer = reply_outer_map(&reply);
    assert_eq!(outer.len(), 34);
    let map_keys = outer
        .iter()
        .filter(|(k, _)| matches!(k, Term::Map(_)))
        .count();
    assert_eq!(map_keys, 2);
    // Every echoed fun carries the seeded legacy `old_uniq` spelling.
    let mut seeded_funs = 0;
    count_funs_with_old_uniq(&reply, 0x0DD0, &mut seeded_funs);
    assert_eq!(seeded_funs, 4, "all four echoed funs use the seeded legacy");
    let mut unseeded_funs = 0;
    count_funs_with_old_uniq(&reply, 0x06CC73A5, &mut unseeded_funs);
    assert_eq!(unseeded_funs, 0, "no fun echoes the standalone spelling");
}

/// Count `NEW_FUN_EXT` funs whose legacy `old_uniq` equals `old_uniq`.
fn count_funs_with_old_uniq(term: &Term, old_uniq: i32, count: &mut usize) {
    match term {
        Term::NewFun(fun) => {
            if fun.old_uniq == old_uniq {
                *count += 1;
            }
        }
        Term::Tuple(items) => {
            for item in items {
                count_funs_with_old_uniq(item, old_uniq, count);
            }
        }
        Term::Map(pairs) => {
            for (k, v) in pairs {
                count_funs_with_old_uniq(k, old_uniq, count);
                count_funs_with_old_uniq(v, old_uniq, count);
            }
        }
        Term::List { elements, .. } => {
            for element in elements {
                count_funs_with_old_uniq(element, old_uniq, count);
            }
        }
        _ => {}
    }
}

#[test]
fn map_ext_rejects_rotated_ordinary_hashmap_pairs() {
    // The same 33-entry integer map serialized twice with rotated wire
    // pair order decodes to identical terms: ordinary keys canonicalize
    // during duplicate admission, so an outer map keyed by both copies
    // is a duplicate-key error (pinned OTP 29.1.2: badarg).
    let rotated = |rotated: bool| {
        let mut entries: Vec<(Term, Term)> = (0..=32)
            .map(|k| (Term::SmallInteger(k), Term::SmallInteger(k)))
            .collect();
        if rotated {
            let first = entries.remove(0);
            entries.push(first);
        }
        Term::Map(entries)
    };
    let mut outer: Vec<(Term, Term)> = vec![
        (rotated(false), Term::SmallInteger(1)),
        (rotated(true), Term::SmallInteger(2)),
    ];
    outer.extend((200..=231).map(|n| (Term::SmallInteger(n), Term::SmallInteger(n))));
    let bytes = encode_with_prefix(&Term::Map(outer));
    assert_eq!(
        decode_with_prefix(&bytes),
        Err(DecodeError::DuplicateMapKey),
        "rotated ordinary pairs are duplicates"
    );
}

#[test]
fn map_ext_rejects_reversed_closure_flatmaps_in_outer_hashmap() {
    // Flatmaps (`<= 32` keys) canonicalize their key order on decode, so two
    // 2-entry flatmaps holding the same two distinct closures `(C1, 1)` and
    // `(C2, 2)` in reversed wire order materialize to equal flatmaps and must
    // be rejected as duplicate keys in a 34-entry outer hashmap (pinned OTP
    // 29.1.2: badarg).
    let closure = |uniq0: u8, old_uniq: i32| {
        Term::NewFun(Box::new(erly_etf::NewFun {
            size: 90,
            arity: 0,
            uniq: [uniq0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
            index: 0,
            module: Atom::known("m"),
            old_index: 0,
            old_uniq,
            pid: erly_symbols::Pid::new(Atom::known("nonode@nohost"), 0, 0, 0),
            free_vars: Vec::new(),
        }))
    };
    let c1 = closure(0xAA, 1);
    let c2 = closure(0xBB, 2);
    let f1 = Term::Map(vec![
        (c1.clone(), Term::SmallInteger(1)),
        (c2.clone(), Term::SmallInteger(2)),
    ]);
    let f2 = Term::Map(vec![
        (c2, Term::SmallInteger(2)),
        (c1, Term::SmallInteger(1)),
    ]);
    let mut outer: Vec<(Term, Term)> =
        vec![(f1, Term::SmallInteger(1)), (f2, Term::SmallInteger(2))];
    outer.extend((0..32).map(|n| (Term::SmallInteger(n), Term::SmallInteger(n))));
    let bytes = encode_with_prefix(&Term::Map(outer));
    assert_eq!(
        decode_with_prefix(&bytes),
        Err(DecodeError::DuplicateMapKey),
        "reversed closure flatmaps canonicalize to duplicate outer keys"
    );
}

#[test]
fn map_ext_rejects_identity_equal_closures_at_flatmap_size() {
    // Fun-table resolution precedes map validation: two wire funs with
    // the same `(module, index, arity, uniq)` resolve to the same
    // fun-table entry even when their legacy `old_index`/`old_uniq`
    // spellings differ (`erl_fun.c` `fun_cmp` keys the entry; the wire
    // legacy fields only seed a fresh stub), so pinned OTP 29.1.2
    // rejects them as duplicate keys in a 2-entry map (live oracle:
    // badarg).
    let closure = |uniq0: u8, old_uniq0: u8| {
        let mut payload = Vec::new();
        payload.push(0); // arity
        payload.push(uniq0);
        payload.extend_from_slice(&[0; 15]); // rest of uniq
        payload.extend_from_slice(&0u32.to_be_bytes()); // index
        payload.extend_from_slice(&0u32.to_be_bytes()); // num_free
        payload.extend_from_slice(&make_node_utf8_atom("m")); // module
        payload.extend_from_slice(&[97, 0]); // old_index
        payload.extend_from_slice(&[97, old_uniq0]); // old_uniq
        payload.push(88); // NEW_PID_EXT creator
        payload.extend_from_slice(&make_node_utf8_atom("remote@host"));
        payload.extend_from_slice(&[0; 12]); // id, serial, creation
        let mut bytes = vec![112];
        bytes.extend_from_slice(&((payload.len() + 4) as u32).to_be_bytes());
        bytes.extend_from_slice(&payload);
        bytes
    };
    let map = [
        vec![131, 116, 0, 0, 0, 2],
        closure(0xAA, 0x01),
        vec![106],
        closure(0xAA, 0x02),
        vec![106],
    ]
    .concat();
    assert_eq!(
        decode_with_prefix(&map),
        Err(DecodeError::DuplicateMapKey),
        "identity-equal fun spellings are duplicates at every map size"
    );
}

#[test]
fn export_and_identity_atoms_precede_later_payloads() {
    let attab = [Atom::known("available")];

    // EXPORT_EXT reads module then function before asking for its arity.
    let export = [113, 82, 0, 82, 1, 0];
    assert_eq!(
        decode_term_resolving_cache_refs(&export, &attab).unwrap_err(),
        DecodeError::InvalidAtomCacheRef { tix: 1 }
    );

    // PID_EXT reads its node atom before its truncated numeric payload.
    let pid = [103, 82, 1];
    assert_eq!(
        decode_term_resolving_cache_refs(&pid, &attab).unwrap_err(),
        DecodeError::InvalidAtomCacheRef { tix: 1 }
    );
}

#[test]
fn new_fun_creator_node_precedes_free_variables() {
    let attab = [Atom::known("module")];
    let mut payload = Vec::new();
    payload.push(0); // arity
    payload.extend_from_slice(&[0; 16]); // uniq
    payload.extend_from_slice(&0u32.to_be_bytes()); // index
    payload.extend_from_slice(&1u32.to_be_bytes()); // num_free
    payload.extend_from_slice(&[82, 0]); // module
    payload.extend_from_slice(&[97, 0, 97, 0]); // old index, old uniq
    payload.push(88); // NEW_PID_EXT creator
    payload.extend_from_slice(&[82, 1]); // creator node
    payload.extend_from_slice(&0u32.to_be_bytes()); // id
    payload.extend_from_slice(&0u32.to_be_bytes()); // serial
    payload.extend_from_slice(&0u32.to_be_bytes()); // creation
    payload.extend_from_slice(&[82, 2]); // free variable

    let mut new_fun = vec![112];
    new_fun.extend_from_slice(&((payload.len() + 4) as u32).to_be_bytes());
    new_fun.extend_from_slice(&payload);
    assert_eq!(
        decode_term_resolving_cache_refs(&new_fun, &attab).unwrap_err(),
        DecodeError::InvalidAtomCacheRef { tix: 1 }
    );
}

#[test]
fn map_ext_rejects_duplicate_exact_keys_with_different_wire_storage() {
    let fun = new_fun_ext_with_free_vars(1, true);
    let mut different_size = fun.clone();
    different_size[1..5].copy_from_slice(&0u32.to_be_bytes());
    let one_byte = vec![97, 1];
    let two_byte = vec![97, 2];
    let nested = |first: &[u8], second: &[u8]| {
        [
            vec![116, 0, 0, 0, 2],
            first.to_vec(),
            vec![106],
            second.to_vec(),
            vec![106],
        ]
        .concat()
    };
    for (label, first, second) in [
        ("integer tag", one_byte.clone(), vec![98, 0, 0, 0, 1]),
        ("bignum padding", one_byte.clone(), vec![110, 2, 0, 1, 0]),
        (
            "aligned bitstring",
            vec![109, 0, 0, 0, 1, 0xd0],
            vec![77, 0, 0, 0, 1, 8, 0xd0],
        ),
        (
            "unused tail bits",
            vec![77, 0, 0, 0, 1, 4, 0xd0],
            vec![77, 0, 0, 0, 1, 4, 0xdf],
        ),
        (
            "map pair order",
            nested(&one_byte, &two_byte),
            nested(&two_byte, &one_byte),
        ),
        ("closure size", fun, different_size),
    ] {
        let input = [
            vec![131, 116, 0, 0, 0, 2],
            first,
            vec![106],
            second,
            vec![106],
        ]
        .concat();
        assert_eq!(
            decode_with_prefix(&input),
            Err(DecodeError::DuplicateMapKey),
            "{label}"
        );
    }
}
