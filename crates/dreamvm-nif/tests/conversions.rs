//! Default-backend legacy conversion coverage.
#![cfg(all(
    feature = "legacy-term-tests",
    not(feature = "term-heap-kernel-migration")
))]

//! Scalar-matrix + derive round-trips for `dreamvm-nif`.
//!
//! Encode/decode agreement is checked against terms this crate builds; the
//! `.beam`-level dogfood (round-trip through a real VM) lives in
//! `dreamvm-test/tests/nif_convert.rs`.

use std::collections::{BTreeMap, HashMap};
use std::marker::PhantomData;

use dreamvm_nif::{
    BigInt, ByteList, Bytes, ConvError, Decode, DecodeRef, Encode, EncodeExt, IoData, TermRef,
};
use dreamvm_term::{Term, VmIdentityDomain};

fn roundtrip_int<T>(v: T)
where
    T: Encode + Copy + std::fmt::Debug + PartialEq + Decode,
{
    let t = v.to_term();
    assert_eq!(
        T::decode(TermRef::new(&t)),
        Ok(v),
        "int round-trip for {v:?}"
    );
}

#[derive(Debug, PartialEq, Encode, Decode)]
struct Envelope<T> {
    value: T,
}

#[derive(Debug, PartialEq, DecodeRef)]
struct BorrowedEnvelope<T> {
    value: T,
}

#[derive(Debug, PartialEq, DecodeRef)]
struct BorrowedPair<'left, 'right> {
    left: &'left str,
    right: &'right [u8],
}

#[derive(Debug, DecodeRef)]
#[term(tuple)]
struct BorrowedTermEnvelope<'a> {
    value: TermRef<'a>,
}

struct WireOnly<T>(PhantomData<fn() -> T>);

impl<T> WireOnly<T> {
    fn new() -> Self {
        Self(PhantomData)
    }
}

impl<T> Encode for WireOnly<T> {
    fn encode(&self, builder: &mut dreamvm_nif::TermBuilder) {
        ().encode(builder);
    }
}

impl<T> Decode for WireOnly<T> {
    fn decode(term: TermRef<'_>) -> Result<Self, ConvError> {
        <()>::decode(term).map(|()| Self::new())
    }
}

impl<'a, T> DecodeRef<'a> for WireOnly<T> {
    fn decode_ref(term: TermRef<'a>) -> Result<Self, ConvError> {
        <()>::decode_ref(term).map(|()| Self::new())
    }
}

struct HasNoCodec;

#[derive(Encode, Decode, DecodeRef)]
struct FieldBoundEnvelope<T> {
    value: WireOnly<T>,
}

#[derive(Encode, Decode)]
enum RecursiveEnvelope<T> {
    Value(T),
    Children(Vec<RecursiveEnvelope<T>>),
}

#[derive(Encode, Decode)]
enum MixedRecursiveField<T> {
    Empty,
    Children(Vec<(T, MixedRecursiveField<T>)>),
}

#[derive(Encode, Decode)]
enum RecursiveWireEnvelope<T> {
    Value(WireOnly<T>),
    Children(Vec<RecursiveWireEnvelope<T>>),
}

mod unrelated {
    use super::*;

    pub(super) struct QualifiedEnvelope<T>(PhantomData<fn() -> T>);

    impl<T> QualifiedEnvelope<T> {
        pub(super) fn new() -> Self {
            Self(PhantomData)
        }
    }

    impl<T> Encode for QualifiedEnvelope<T> {
        fn encode(&self, builder: &mut dreamvm_nif::TermBuilder) {
            ().encode(builder);
        }
    }

    impl<T> Decode for QualifiedEnvelope<T> {
        fn decode(term: TermRef<'_>) -> Result<Self, ConvError> {
            <()>::decode(term).map(|()| Self::new())
        }
    }
}

#[derive(Encode, Decode)]
struct QualifiedEnvelope<T> {
    value: unrelated::QualifiedEnvelope<T>,
}

trait WireAssociation {
    type Value;
}

impl WireAssociation for HasNoCodec {
    type Value = i64;
}

#[derive(Encode, Decode)]
struct AssociatedEnvelope<T: WireAssociation> {
    value: T::Value,
}

#[derive(Encode, Decode)]
struct CodecWithoutDefault(i64);

#[derive(Encode, Decode)]
struct GenericDefaultList<T> {
    #[term(default)]
    values: Vec<T>,
}

#[test]
fn generic_derives_add_their_own_codec_bounds() {
    let encoded = Envelope { value: 42_i64 }.into_term();
    assert_eq!(
        Envelope::<i64>::decode(TermRef::new(&encoded)),
        Ok(Envelope { value: 42 })
    );

    let encoded = Envelope {
        value: "hello".to_owned(),
    }
    .into_term();
    let borrowed = BorrowedEnvelope::<&str>::decode_ref(TermRef::new(&encoded));
    assert_eq!(borrowed, Ok(BorrowedEnvelope { value: "hello" }));
}

#[test]
fn arbitrary_term_views_compose_inside_borrowed_derives_without_detaching() {
    let encoded = Term::tuple(vec![
        Term::atom(erly_symbols::Atom::known("borrowed_term_envelope")),
        Term::int(42),
    ]);
    let input = TermRef::new(&encoded);
    let envelope = BorrowedTermEnvelope::decode_ref(input).expect("borrowed term envelope");
    let field = &input.raw().as_tuple().expect("tuple envelope")[1];

    assert!(std::ptr::eq(field, envelope.value.raw()));
    assert_eq!(envelope.value.decode::<i64>(), Ok(42));
}

#[test]
fn generic_derives_bound_the_converted_field_instead_of_every_parameter() {
    let encoded = FieldBoundEnvelope::<HasNoCodec> {
        value: WireOnly::new(),
    }
    .into_term();

    assert!(FieldBoundEnvelope::<HasNoCodec>::decode(TermRef::new(&encoded)).is_ok());
    assert!(FieldBoundEnvelope::<HasNoCodec>::decode_ref(TermRef::new(&encoded)).is_ok());
}

#[test]
fn field_bound_inference_keeps_recursive_protocols_usable() {
    let encoded = RecursiveEnvelope::Children(vec![RecursiveEnvelope::Value(42_i64)]).into_term();
    assert!(RecursiveEnvelope::<i64>::decode(TermRef::new(&encoded)).is_ok());
}

#[test]
fn recursive_field_inference_keeps_generic_sibling_bounds() {
    let encoded =
        MixedRecursiveField::Children(vec![(7_i64, MixedRecursiveField::Empty)]).into_term();
    assert!(MixedRecursiveField::<i64>::decode(TermRef::new(&encoded)).is_ok());
}

#[test]
fn recursive_self_does_not_reintroduce_a_marker_bound() {
    let encoded = RecursiveWireEnvelope::Children(vec![RecursiveWireEnvelope::Value(WireOnly::<
        HasNoCodec,
    >::new())])
    .into_term();
    assert!(RecursiveWireEnvelope::<HasNoCodec>::decode(TermRef::new(&encoded)).is_ok());
}

#[test]
fn qualified_type_with_the_same_name_is_not_treated_as_self() {
    let encoded = QualifiedEnvelope::<HasNoCodec> {
        value: unrelated::QualifiedEnvelope::new(),
    }
    .into_term();
    assert!(QualifiedEnvelope::<HasNoCodec>::decode(TermRef::new(&encoded)).is_ok());
}

#[test]
fn associated_wire_type_receives_its_own_codec_bound() {
    let encoded = AssociatedEnvelope::<HasNoCodec> { value: 17 }.into_term();
    assert!(AssociatedEnvelope::<HasNoCodec>::decode(TermRef::new(&encoded)).is_ok());
}

#[test]
fn generic_default_bounds_the_field_instead_of_its_element() {
    let empty_map = Term::map_from_pairs(Vec::new());
    assert!(
        GenericDefaultList::<CodecWithoutDefault>::decode(TermRef::new(&empty_map))
            .is_ok_and(|decoded| decoded.values.is_empty())
    );
}

#[test]
fn borrowed_derives_support_more_than_one_output_lifetime() {
    let encoded = Term::map_from_pairs(vec![
        (atom_key("left"), "left".to_owned().into_term()),
        (
            atom_key("right"),
            Bytes::copy_from_slice(b"right").into_term(),
        ),
    ]);
    let borrowed = BorrowedPair::decode_ref(TermRef::new(&encoded));
    assert_eq!(
        borrowed,
        Ok(BorrowedPair {
            left: "left",
            right: b"right",
        })
    );
}

struct EncodesTwice;

impl Encode for EncodesTwice {
    fn encode(&self, builder: &mut dreamvm_nif::TermBuilder) {
        1_u8.encode(builder);
        2_u8.encode(builder);
    }
}

#[test]
#[should_panic(expected = "Encode must produce exactly one term")]
fn a_custom_encoder_cannot_silently_replace_its_first_term() {
    let _ = EncodesTwice.into_term();
}

#[test]
fn integer_matrix_round_trips_including_the_bignum_band() {
    roundtrip_int(0i8);
    roundtrip_int(i8::MIN);
    roundtrip_int(i16::MAX);
    roundtrip_int(-12345i32);
    roundtrip_int(u8::MAX);
    roundtrip_int(u16::MAX);
    roundtrip_int(u32::MAX);
    roundtrip_int(1_000_000_000isize);
    roundtrip_int(7_000_000_000usize); // > u32, still fits smallint band

    // The i61 boundary: i64::MAX / MIN and u64::MAX all box as bignums under
    // `Term::int` / `Term::bigint`, and must still decode (a smallint-only
    // decode would wrongly reject them).
    roundtrip_int(i64::MAX);
    roundtrip_int(i64::MIN);
    roundtrip_int(u64::MAX);
    roundtrip_int(1i64 << 60); // just past SMALL_MAX
}

#[test]
fn integer_out_of_range_is_int_range_not_wrong_type() {
    let big = u64::MAX.to_term();
    assert_eq!(
        i32::decode(TermRef::new(&big)),
        Err(ConvError::int_range("i32"))
    );
    let negative = (-1i64).to_term();
    assert_eq!(
        u8::decode(TermRef::new(&negative)),
        Err(ConvError::int_range("u8"))
    );
}

#[test]
fn non_integer_decoded_as_integer_is_wrong_type() {
    let float = 2.5f64.to_term();
    assert_eq!(
        i64::decode(TermRef::new(&float)),
        Err(ConvError::wrong_type("integer", TermRef::new(&float)))
    );
}

#[test]
fn bool_atom_and_float_round_trip() {
    assert_eq!(bool::decode(TermRef::new(&true.to_term())), Ok(true));
    assert_eq!(bool::decode(TermRef::new(&false.to_term())), Ok(false));
    assert_eq!(f64::decode(TermRef::new(&2.5f64.to_term())), Ok(2.5));
    assert_eq!(f32::decode(TermRef::new(&1.5f32.to_term())), Ok(1.5f32));

    // Unknown atom is not a boolean; the string compare simply misses -- no
    // atom-table growth.
    let other = Term::atom(erly_symbols::Atom::known("maybe"));
    assert_eq!(
        bool::decode(TermRef::new(&other)),
        Err(ConvError::wrong_type(
            "boolean atom true or false",
            TermRef::new(&other)
        ))
    );
}

#[test]
fn atom_round_trips_by_content() {
    let a = erly_symbols::Atom::known("hello_world");
    let t = a.clone().to_term();
    assert_eq!(erly_symbols::Atom::decode(TermRef::new(&t)), Ok(a));
}

#[test]
fn canonical_process_identities_round_trip() {
    let node = erly_symbols::Atom::known("codec@host");
    let pid = erly_symbols::Pid::new(node.clone(), 7, 3, 1);
    let reference = erly_symbols::Ref::new(node.clone(), 1, &[11, 12, 13]).unwrap();
    let port = erly_symbols::Port::new(node, 42, 1);

    let pid_term = pid.to_term();
    assert_eq!(erly_symbols::Pid::decode(TermRef::new(&pid_term)), Ok(pid));

    let ref_term = reference.to_term();
    assert_eq!(
        erly_symbols::Ref::decode(TermRef::new(&ref_term)),
        Ok(reference)
    );

    let port_term = port.to_term();
    assert_eq!(
        erly_symbols::Port::decode(TermRef::new(&port_term)),
        Ok(port)
    );
}

#[test]
fn vm_scoped_process_identities_preserve_provenance() {
    let domain = VmIdentityDomain::new();
    let pid = domain.mint_pid(7, 3).unwrap();
    let reference = domain.mint_ref([11, 12, 13]).unwrap();
    let port = domain.mint_port(42).unwrap();

    let decoded_pid = dreamvm_term::Pid::decode(TermRef::new(&pid.to_term())).expect("PID decodes");
    let decoded_ref =
        dreamvm_term::Ref::decode(TermRef::new(&reference.to_term())).expect("ref decodes");
    let decoded_port =
        dreamvm_term::Port::decode(TermRef::new(&port.to_term())).expect("port decodes");

    assert_eq!(decoded_pid.local_parts(&domain), Some((7, 3)));
    assert_eq!(
        decoded_ref.local_parts(&domain),
        Some([11, 12, 13].as_slice())
    );
    assert_eq!(decoded_port.local_parts(&domain), Some(42));
}

#[test]
fn canonical_identity_codec_does_not_invent_local_authority() {
    let domain = VmIdentityDomain::new();
    let local = domain.mint_pid(7, 3).unwrap();
    let canonical = local.to_erly();
    let term = canonical.to_term();
    let decoded = dreamvm_term::Pid::decode(TermRef::new(&term)).expect("PID decodes");

    assert_eq!(decoded.to_erly(), canonical);
    assert_eq!(decoded.local_parts(&domain), None);
}

#[test]
fn borrowing_set_round_trips() {
    let bin = Bytes::copy_from_slice(b"hello").to_term();
    assert_eq!(
        <&[u8]>::decode_ref(TermRef::new(&bin)),
        Ok(b"hello".as_slice())
    );
    assert_eq!(<&str>::decode_ref(TermRef::new(&bin)), Ok("hello"));

    // Owned counterparts: a binary decodes to `Bytes` (NOT `Vec<u8>`, which is
    // the list container) and `String`.
    assert_eq!(
        Bytes::decode(TermRef::new(&bin)),
        Ok(Bytes::from(b"hello".to_vec()))
    );
    assert_eq!(String::decode(TermRef::new(&bin)), Ok("hello".to_string()));

    // `Bytes` round-trips through encode (as a binary), and its by-value
    // `into_term` moves the buffer.
    let rt = Bytes::from(b"hello".to_vec()).into_term();
    assert_eq!(
        Bytes::decode(TermRef::new(&rt)),
        Ok(Bytes::from(b"hello".to_vec()))
    );
}

#[test]
fn borrowed_values_encode_without_intermediate_owners() {
    let text = "hello".to_term();
    assert_eq!(String::decode(TermRef::new(&text)), Ok("hello".to_owned()));

    let values = [1_i64, 2, 3];
    let list = values.as_slice().to_term();
    assert_eq!(Vec::<i64>::decode(TermRef::new(&list)), Ok(values.to_vec()));

    let bytes = [104_u8, 105];
    let byte_list = bytes.as_slice().to_term();
    assert!(!byte_list.is_binary());
    assert_eq!(
        Vec::<u8>::decode(TermRef::new(&byte_list)),
        Ok(bytes.to_vec())
    );
}

#[test]
fn explicit_byte_list_round_trips_as_a_proper_list() {
    let encoded = ByteList::from(vec![1, 2, 255]).into_term();
    assert!(!encoded.is_binary());
    assert_eq!(
        ByteList::decode(TermRef::new(&encoded)),
        Ok(ByteList::from(vec![1, 2, 255]))
    );
    let binary = Bytes::from(vec![1, 2, 255]).into_term();
    assert!(ByteList::decode(TermRef::new(&binary)).is_err());
}

#[test]
fn rust_unit_is_the_empty_beam_tuple() {
    let empty_tuple = ().to_term();
    assert_eq!(empty_tuple.as_tuple(), Some([].as_slice()));
    assert_eq!(<()>::decode(TermRef::new(&empty_tuple)), Ok(()));
    assert_eq!(<()>::decode_ref(TermRef::new(&empty_tuple)), Ok(()));

    let nil = Term::atom(erly_symbols::Atom::known("nil"));
    assert!(<()>::decode(TermRef::new(&nil)).is_err());
}

#[test]
fn str_decode_rejects_invalid_utf8() {
    let bin = Bytes::from([0xffu8, 0xfe].to_vec()).to_term();
    assert_eq!(
        <&str>::decode_ref(TermRef::new(&bin)),
        Err(ConvError::invalid_utf8(0))
    );
}

#[test]
fn term_error_folds_to_badarg() {
    let got = Term::atom(erly_symbols::Atom::known("unknown"));
    let _exc: dreamvm_error::Exception =
        ConvError::unknown_variant(&["known"], TermRef::new(&got)).into();
}

// --- derives ---------------------------------------------------------------

#[derive(Debug, PartialEq, Decode, Encode)]
struct Point {
    x: i64,
    y: i64,
}

#[derive(Debug, PartialEq, Decode, Encode)]
struct ByteShapes {
    binary: Bytes,
    #[term(byte_list)]
    byte_list: Vec<u8>,
}

// `#[term(tuple)]` -> a TAGGED tuple `{pair, A, B}`; the tag defaults to
// snake(TypeName). This is the frozen record shape (02): Erlang records are
// tagged tuples, so a bare positional tuple is not a struct shape.
#[derive(Debug, PartialEq, Decode, Encode)]
#[term(tuple)]
struct Pair {
    a: u32,
    b: u32,
}

// Explicit tag override: `{rgb, R, G, B}`.
#[derive(Debug, PartialEq, Decode, Encode)]
#[term(tuple, tag = "rgb")]
struct Rgb {
    r: u8,
    g: u8,
    b: u8,
}

#[derive(Debug, PartialEq, Decode, Encode)]
struct WithDefault {
    present: i64,
    #[term(default)]
    absent: i64,
    #[term(rename = "erl_key")]
    renamed: bool,
}

#[derive(Debug, PartialEq, Decode, Encode)]
enum Msg {
    Ping,
    Pong(i64),
    Data {
        len: u32,
        ok: bool,
    },
    #[term(tuple)]
    Raw {
        a: i64,
        b: i64,
    },
    #[term(rename = "bye")]
    Goodbye,
}

#[derive(Debug, PartialEq, Decode, Encode)]
enum OptionalPayload {
    Configure { retries: u32, note: Option<String> },
}

#[allow(non_snake_case)]
#[derive(Debug, PartialEq, Decode, Encode)]
struct CanonicalFieldNames {
    r#type: u8,
    TCPStatus: u16,
    version2ID: u32,
    already_snake: bool,
    #[term(rename = "Exact.WireName")]
    explicit_name: i64,
}

#[derive(Debug, PartialEq, Decode, Encode)]
#[term(tuple)]
struct HTTP2Response(u16);

#[allow(clippy::upper_case_acronyms)]
#[derive(Debug, PartialEq, Decode, Encode)]
enum CanonicalVariantNames {
    TCPReady,
    HTTP2Error(u16),
    AlreadySnake,
    #[term(rename = "Exact.Variant")]
    Explicit,
}

#[dreamvm_nif::resource]
struct HTTP2Session;

#[allow(non_camel_case_types)]
#[dreamvm_nif::resource]
struct r#match;

#[dreamvm_nif::resource(name = "Exact.Resource")]
struct ExplicitResourceName;

#[test]
fn struct_map_default_round_trips() {
    let p = Point { x: 3, y: -4 };
    let t = Point { x: 3, y: -4 }.to_term();
    assert!(t.is_map(), "struct defaults to a map");
    assert_eq!(Point::decode(TermRef::new(&t)), Ok(p));
}

#[test]
fn derived_byte_fields_keep_binary_and_list_shapes_distinct() {
    let value = ByteShapes {
        binary: Bytes::from(vec![1, 2, 3]),
        byte_list: vec![4, 5, 6],
    };
    let encoded = ByteShapes {
        binary: Bytes::from(vec![1, 2, 3]),
        byte_list: vec![4, 5, 6],
    }
    .into_term();

    let binary = dreamvm_nif::__private::map_get(&encoded, "binary").expect("binary field");
    assert_eq!(binary.as_binary(), Some([1, 2, 3].as_slice()));

    let byte_list =
        dreamvm_nif::__private::map_get(&encoded, "byte_list").expect("byte-list field");
    assert_eq!(
        Vec::<u8>::decode(TermRef::new(byte_list)),
        Ok(vec![4, 5, 6])
    );
    assert!(!byte_list.is_binary());
    assert_eq!(ByteShapes::decode(TermRef::new(&encoded)), Ok(value));
}

#[test]
fn inferred_wire_names_are_canonical_and_explicit_names_are_unchanged() {
    let value = CanonicalFieldNames {
        r#type: 1,
        TCPStatus: 200,
        version2ID: 7,
        already_snake: true,
        explicit_name: -1,
    };
    let encoded = value.to_term();

    for key in [
        "type",
        "tcp_status",
        "version2_id",
        "already_snake",
        "Exact.WireName",
    ] {
        assert!(
            dreamvm_nif::__private::map_get(&encoded, key).is_some(),
            "missing inferred map key {key:?}"
        );
    }
    assert!(dreamvm_nif::__private::map_get(&encoded, "r#type").is_none());
    assert_eq!(
        CanonicalFieldNames::decode(TermRef::new(&encoded)),
        Ok(value)
    );

    let record = HTTP2Response(204).to_term();
    let elements = record.as_tuple().expect("tagged tuple");
    assert_eq!(
        elements[0].as_atom().map(|atom| atom.atom().as_str()),
        Some("http2_response")
    );

    let variants = [
        (CanonicalVariantNames::TCPReady, "tcp_ready"),
        (CanonicalVariantNames::AlreadySnake, "already_snake"),
        (CanonicalVariantNames::Explicit, "Exact.Variant"),
    ];
    for (variant, expected) in variants {
        assert_eq!(
            variant.to_term().as_atom().map(|atom| atom.atom().as_str()),
            Some(expected)
        );
    }
    let error = CanonicalVariantNames::HTTP2Error(500).to_term();
    assert_eq!(
        error.as_tuple().expect("tagged tuple")[0]
            .as_atom()
            .map(|atom| atom.atom().as_str()),
        Some("http2_error")
    );

    assert_eq!(
        <HTTP2Session as dreamvm_nif::NifResource>::RESOURCE_NAME,
        "http2_session"
    );
    assert_eq!(
        <r#match as dreamvm_nif::NifResource>::RESOURCE_NAME,
        "match"
    );
    assert_eq!(
        <ExplicitResourceName as dreamvm_nif::NifResource>::RESOURCE_NAME,
        "Exact.Resource"
    );
}

#[test]
fn struct_missing_key_is_missing_key_error() {
    // A map without `y`.
    let t = Term::map_from_pairs(vec![(
        Term::atom(erly_symbols::Atom::known("x")),
        1i64.to_term(),
    )]);
    assert_eq!(
        Point::decode(TermRef::new(&t)),
        Err(ConvError::missing_key("y").at_field("y"))
    );
}

#[test]
fn struct_rejects_non_map_and_non_atom_keys() {
    let integer = 42i64.to_term();
    assert_eq!(
        Point::decode(TermRef::new(&integer)),
        Err(ConvError::wrong_type("map", TermRef::new(&integer)))
    );

    let bad_key = 3i64.to_term();
    let map = Term::map_from_pairs(vec![
        (atom_key("x"), 1i64.to_term()),
        (atom_key("y"), 2i64.to_term()),
        (bad_key.clone(), 4i64.to_term()),
    ]);
    assert_eq!(
        Point::decode(TermRef::new(&map)),
        Err(ConvError::non_atom_key(TermRef::new(&bad_key)))
    );
}

#[test]
fn struct_tuple_and_record_round_trip() {
    let pair = Pair { a: 1, b: 2 };
    let t = Pair { a: 1, b: 2 }.to_term();
    // Tagged tuple: {pair, 1, 2} -- arity 3, slot 0 is the snake(TypeName) tag.
    let elems = t.as_tuple().expect("tagged tuple");
    assert_eq!(elems.len(), 3);
    assert_eq!(elems[0].as_atom().map(|a| a.atom().as_str()), Some("pair"));
    assert_eq!(Pair::decode(TermRef::new(&t)), Ok(pair));

    let rgb = Rgb {
        r: 10,
        g: 20,
        b: 30,
    };
    let t = Rgb {
        r: 10,
        g: 20,
        b: 30,
    }
    .to_term();
    // {rgb, 10, 20, 30}
    let elems = t.as_tuple().expect("record is a tuple");
    assert_eq!(elems.len(), 4);
    assert_eq!(elems[0].as_atom().map(|a| a.atom().as_str()), Some("rgb"));
    assert_eq!(Rgb::decode(TermRef::new(&t)), Ok(rgb));
}

#[test]
fn field_default_and_rename_round_trip() {
    // Full map encodes and decodes.
    let full = WithDefault {
        present: 7,
        absent: 9,
        renamed: true,
    };
    let t = WithDefault {
        present: 7,
        absent: 9,
        renamed: true,
    }
    .to_term();
    assert_eq!(WithDefault::decode(TermRef::new(&t)), Ok(full));

    // A map missing `absent` decodes it to Default (0); `renamed` reads the
    // `erl_key` atom.
    let partial = Term::map_from_pairs(vec![
        (
            Term::atom(erly_symbols::Atom::known("present")),
            7i64.to_term(),
        ),
        (
            Term::atom(erly_symbols::Atom::known("erl_key")),
            false.to_term(),
        ),
    ]);
    assert_eq!(
        WithDefault::decode(TermRef::new(&partial)),
        Ok(WithDefault {
            present: 7,
            absent: 0,
            renamed: false,
        })
    );
}

#[test]
fn enum_tagged_tuple_round_trips() {
    for msg in [
        Msg::Ping,
        Msg::Pong(42),
        Msg::Data { len: 5, ok: true },
        Msg::Raw { a: 1, b: 2 },
        Msg::Goodbye,
    ] {
        let encoded = clone_encode(&msg);
        assert_eq!(Msg::decode(TermRef::new(&encoded)), Ok(msg));
    }
}

#[test]
fn enum_unit_variant_is_a_bare_atom_and_rename_applies() {
    assert_eq!(
        Msg::Ping.to_term().as_atom().map(|a| a.atom().as_str()),
        Some("ping")
    );
    assert_eq!(
        Msg::Goodbye.to_term().as_atom().map(|a| a.atom().as_str()),
        Some("bye")
    );
}

#[test]
fn enum_struct_variant_default_is_map_payload_tuple_override_is_positional() {
    // Data -> {data, #{len => .., ok => ..}}
    let d = Msg::Data { len: 5, ok: true }.to_term();
    let elems = d.as_tuple().expect("tuple");
    assert_eq!(elems[0].as_atom().map(|a| a.atom().as_str()), Some("data"));
    assert!(elems[1].is_map(), "default struct-variant payload is a map");

    // Raw (#[term(tuple)]) -> {raw, A, B}
    let r = Msg::Raw { a: 1, b: 2 }.to_term();
    let elems = r.as_tuple().expect("tuple");
    assert_eq!(elems.len(), 3);
    assert_eq!(elems[0].as_atom().map(|a| a.atom().as_str()), Some("raw"));
    assert_eq!(elems[1].as_int(), Some(1));
}

#[test]
fn enum_struct_variant_optional_field_may_be_absent_and_is_omitted() {
    let encoded_by_ref = OptionalPayload::Configure {
        retries: 3,
        note: None,
    }
    .to_term();
    let encoded_owned = OptionalPayload::Configure {
        retries: 3,
        note: None,
    }
    .into_term();

    for encoded in [encoded_by_ref, encoded_owned] {
        let elems = encoded.as_tuple().expect("tagged tuple");
        let payload = &elems[1];
        assert!(dreamvm_nif::__private::map_get(payload, "note").is_none());
        assert_eq!(
            OptionalPayload::decode(TermRef::new(&encoded)),
            Ok(OptionalPayload::Configure {
                retries: 3,
                note: None,
            })
        );
    }
}

#[test]
fn enum_struct_variant_rejects_non_atom_payload_keys() {
    let bad_key = 9u32.to_term();
    let encoded = Term::tuple(vec![
        atom_key("configure"),
        Term::map_from_pairs(vec![
            (atom_key("retries"), 3u32.to_term()),
            (bad_key.clone(), 10u32.to_term()),
        ]),
    ]);
    assert_eq!(
        OptionalPayload::decode(TermRef::new(&encoded)),
        Err(ConvError::non_atom_key(TermRef::new(&bad_key)).at_field("configure"))
    );
}

#[test]
fn enum_unknown_tag_is_unknown_variant() {
    let bogus = Term::atom(erly_symbols::Atom::known("nope"));
    assert_eq!(
        Msg::decode(TermRef::new(&bogus)),
        Err(ConvError::unknown_variant(
            &["ping", "pong", "data", "raw", "bye"],
            TermRef::new(&bogus)
        ))
    );
    let bogus_tuple = Term::tuple(vec![
        Term::atom(erly_symbols::Atom::known("nope")),
        1i64.to_term(),
    ]);
    assert_eq!(
        Msg::decode(TermRef::new(&bogus_tuple)),
        Err(ConvError::unknown_variant(
            &["ping", "pong", "data", "raw", "bye"],
            TermRef::new(&bogus_tuple)
        ))
    );
}

// --- Option<T> absent-key tolerance (the field-addition mechanism) ----------

#[derive(Debug, PartialEq, Decode, Encode)]
struct PointOpt {
    x: i64,
    label: Option<String>,
}

/// A stricter reader of the same wire shape: `label` is REQUIRED. Used to prove
/// that a `None` OMITS the key (rather than writing a `nil` atom).
#[derive(Debug, PartialEq, Decode)]
struct RequiresLabel {
    #[allow(dead_code)]
    x: i64,
    #[allow(dead_code)]
    label: String,
}

fn atom_key(name: &str) -> Term {
    Term::atom(erly_symbols::Atom::known(name))
}

#[test]
fn option_field_absent_key_decodes_none() {
    // A map the "older" producer built without `label`: the added field is None.
    let map = Term::map_from_pairs(vec![(atom_key("x"), 7i64.to_term())]);
    assert_eq!(
        PointOpt::decode(TermRef::new(&map)),
        Ok(PointOpt { x: 7, label: None })
    );
}

#[test]
fn option_field_present_key_decodes_some_inner() {
    let map = Term::map_from_pairs(vec![
        (atom_key("x"), 7i64.to_term()),
        (atom_key("label"), "hi".to_owned().to_term()),
    ]);
    assert_eq!(
        PointOpt::decode(TermRef::new(&map)),
        Ok(PointOpt {
            x: 7,
            label: Some("hi".into()),
        })
    );
}

#[test]
fn option_none_omits_the_key_on_encode() {
    // Encoding `None` leaves the key OUT entirely (not a `nil` atom): a decoder
    // that requires `label` sees a genuinely absent key.
    let omitted = PointOpt { x: 7, label: None }.to_term();
    assert_eq!(
        RequiresLabel::decode(TermRef::new(&omitted)),
        Err(ConvError::missing_key("label").at_field("label"))
    );

    // And `Some` round-trips through encode/decode.
    let rt = PointOpt {
        x: 1,
        label: Some("origin".into()),
    }
    .to_term();
    assert_eq!(
        PointOpt::decode(TermRef::new(&rt)),
        Ok(PointOpt {
            x: 1,
            label: Some("origin".into()),
        })
    );
}

// --- DecodeRef: zero-copy borrows, with a Copy scalar alongside -------------

#[derive(Debug, PartialEq, DecodeRef)]
struct BorrowedView<'a> {
    name: &'a str,
    blob: &'a [u8],
    // A Copy scalar decodes owned; it satisfies DecodeRef for any lifetime, so
    // a borrow struct can carry it next to its `&str`/`&[u8]` fields.
    id: i64,
}

#[test]
fn decode_ref_borrows_str_and_bytes_beside_a_scalar() {
    let map = Term::map_from_pairs(vec![
        (atom_key("name"), "neo".to_owned().to_term()),
        (atom_key("blob"), Bytes::from(vec![1u8, 2, 3]).to_term()),
        (atom_key("id"), 42i64.to_term()),
    ]);
    let view = BorrowedView::decode_ref(TermRef::new(&map)).expect("decode_ref");
    assert_eq!(
        view,
        BorrowedView {
            name: "neo",
            blob: &[1, 2, 3],
            id: 42,
        }
    );
}

// --- #[term(untagged)] decode-only union ------------------------------------

#[derive(Debug, PartialEq, Decode, DecodeRef)]
struct Route {
    zone: i64,
}

#[derive(Debug, PartialEq, Decode, DecodeRef)]
#[term(untagged)]
enum Inbound {
    Plan(Route), // map-shaped
    Tick(i64),   // int-shaped
}

#[test]
fn untagged_first_match_structural_decode() {
    // A map structurally decodes as the first matching variant (Plan).
    let map = Term::map_from_pairs(vec![(atom_key("zone"), 9i64.to_term())]);
    assert_eq!(
        Inbound::decode(TermRef::new(&map)),
        Ok(Inbound::Plan(Route { zone: 9 }))
    );
    // ...and the borrowed derive walks the same first-match order.
    assert_eq!(
        Inbound::decode_ref(TermRef::new(&map)),
        Ok(Inbound::Plan(Route { zone: 9 }))
    );

    // A bare int falls through to Tick.
    assert_eq!(
        Inbound::decode(TermRef::new(&42i64.to_term())),
        Ok(Inbound::Tick(42))
    );

    // A term matching NO variant is the open-world case -> UnknownVariant (the
    // messaging layer turns this into `Delivery::Foreign`; the derive only
    // makes the decode fallible).
    let garbage = Bytes::from(b"garbage".to_vec()).to_term();
    assert_eq!(
        Inbound::decode(TermRef::new(&garbage)),
        Err(ConvError::unknown_variant(
            &["plan", "tick"],
            TermRef::new(&garbage)
        ))
    );
}

/// `Msg` is not `Clone` (its derives are conversion-only), so encode a fresh
/// copy by matching. Keeps the round-trip test's intent (decode == original)
/// without adding a `Clone` derive that the type does not otherwise want.
fn clone_encode(msg: &Msg) -> Term {
    match msg {
        Msg::Ping => Msg::Ping,
        Msg::Pong(n) => Msg::Pong(*n),
        Msg::Data { len, ok } => Msg::Data { len: *len, ok: *ok },
        Msg::Raw { a, b } => Msg::Raw { a: *a, b: *b },
        Msg::Goodbye => Msg::Goodbye,
    }
    .to_term()
}

// ===========================================================================
// v0.8 B2 -- containers, bignums, iodata
// ===========================================================================

/// Build an (im)proper list `[e0, e1, ... | tail]` from element terms.
fn cons_list(elems: Vec<Term>, tail: Term) -> Term {
    let mut acc = tail;
    for e in elems.into_iter().rev() {
        acc = Term::cons(e, acc);
    }
    acc
}

// --- Vec<T> <-> proper list -------------------------------------------------

#[test]
fn vec_list_round_trips_including_nesting_and_empty() {
    // Scalars.
    let v = vec![1i64, 2, 3];
    let t = v.clone().to_term();
    assert_eq!(Vec::<i64>::decode(TermRef::new(&t)), Ok(v));

    // Empty list.
    let empty: Vec<i64> = vec![];
    let t = empty.clone().to_term();
    assert_eq!(Vec::<i64>::decode(TermRef::new(&t)), Ok(empty));

    // Strings (each element a binary).
    let words = vec!["a".to_string(), "bb".to_string()];
    let t = words.clone().to_term();
    assert_eq!(Vec::<String>::decode(TermRef::new(&t)), Ok(words));

    // Nested: a list of tuples -- the demo-blocking `Vec<(i64, String)>` shape.
    let pairs = vec![(1i64, "one".to_string()), (2, "two".to_string())];
    let t = pairs.clone().to_term();
    assert_eq!(Vec::<(i64, String)>::decode(TermRef::new(&t)), Ok(pairs));

    // A list of lists.
    let matrix = vec![vec![1i64, 2], vec![3]];
    let t = matrix.clone().to_term();
    assert_eq!(Vec::<Vec<i64>>::decode(TermRef::new(&t)), Ok(matrix));
}

#[test]
fn vec_decode_rejects_improper_list_never_truncates() {
    // `[1 | 2]` -- a cons whose tail is neither nil nor a cons.
    let improper = Term::cons(1i64.to_term(), 2i64.to_term());
    let tail = 2i64.to_term();
    assert_eq!(
        Vec::<i64>::decode(TermRef::new(&improper)),
        Err(ConvError::improper_list(TermRef::new(&tail)).at_index(1)),
        "an improper tail is rejected, not silently dropped"
    );

    // `[1, 2 | 3]` -- improper after several proper cells.
    let improper2 = cons_list(vec![1i64.to_term(), 2i64.to_term()], 3i64.to_term());
    let tail = 3i64.to_term();
    assert_eq!(
        Vec::<i64>::decode(TermRef::new(&improper2)),
        Err(ConvError::improper_list(TermRef::new(&tail)).at_index(2))
    );
}

#[test]
fn vec_decode_of_a_non_list_is_wrong_type() {
    // A bare integer is not a list at all (distinct from an improper list).
    let integer = 42i64.to_term();
    assert_eq!(
        Vec::<i64>::decode(TermRef::new(&integer)),
        Err(ConvError::wrong_type("list", TermRef::new(&integer)))
    );
}

/// The B6 hand-off derive-level test: a derived struct with a `Vec` field fed
/// an improper list surfaces the `ImproperList` error cleanly (propagated
/// through the field decode), not a truncated vector.
#[derive(Debug, PartialEq, Decode)]
struct HasList {
    xs: Vec<i64>,
}

#[test]
fn derived_struct_vec_field_rejects_improper_list() {
    // `#{xs => [1, 2 | 3]}`
    let improper = cons_list(vec![1i64.to_term(), 2i64.to_term()], 3i64.to_term());
    let tail = 3i64.to_term();
    let map = Term::map_from_pairs(vec![(atom_key("xs"), improper)]);
    assert_eq!(
        HasList::decode(TermRef::new(&map)),
        Err(ConvError::improper_list(TermRef::new(&tail))
            .at_index(2)
            .at_field("xs"))
    );

    // The proper-list control decodes fine.
    let proper = vec![1i64, 2, 3].to_term();
    let map = Term::map_from_pairs(vec![(atom_key("xs"), proper)]);
    assert_eq!(
        HasList::decode(TermRef::new(&map)),
        Ok(HasList { xs: vec![1, 2, 3] })
    );
}

// --- tuples -----------------------------------------------------------------

#[test]
fn tuple_round_trips_across_arities() {
    let two = (1i64, "hi".to_string());
    let t = two.clone().to_term();
    assert_eq!(<(i64, String)>::decode(TermRef::new(&t)), Ok(two));

    let three = (10u8, 20u8, 30u8);
    let t = three.to_term();
    assert_eq!(<(u8, u8, u8)>::decode(TermRef::new(&t)), Ok(three));

    // A 1-tuple `{X}`.
    let one = (7i64,);
    let t = one.to_term();
    assert!(t.as_tuple().is_some_and(|e| e.len() == 1));
    assert_eq!(<(i64,)>::decode(TermRef::new(&t)), Ok(one));
}

#[test]
fn tuple_wrong_arity_or_shape_is_wrong_type() {
    // A 2-tuple decoded as a 3-tuple.
    let t = (1i64, 2i64).to_term();
    assert_eq!(
        <(i64, i64, i64)>::decode(TermRef::new(&t)),
        Err(ConvError::wrong_type(
            "tuple with 3 elements",
            TermRef::new(&t)
        ))
    );
    // A non-tuple.
    let integer = 42i64.to_term();
    assert_eq!(
        <(i64, i64)>::decode(TermRef::new(&integer)),
        Err(ConvError::wrong_type(
            "tuple with 2 elements",
            TermRef::new(&integer)
        ))
    );
}

// --- Option<T> (bare-value container) ---------------------------------------

#[test]
fn option_container_uses_the_nil_atom() {
    // None <-> the atom `nil`.
    let none: Option<i64> = None;
    let t = none.to_term();
    assert_eq!(t.as_atom().map(|a| a.atom().as_str()), Some("nil"));
    assert_eq!(Option::<i64>::decode(TermRef::new(&t)), Ok(None));

    // Some(v) <-> v.
    let some = Some(99i64);
    let t = some.to_term();
    assert_eq!(Option::<i64>::decode(TermRef::new(&t)), Ok(Some(99)));

    // A list of options -- the container composes.
    let opts = vec![Some(1i64), None, Some(3)];
    let t = opts.clone().to_term();
    assert_eq!(Vec::<Option<i64>>::decode(TermRef::new(&t)), Ok(opts));
}

// --- maps -------------------------------------------------------------------

#[test]
fn hashmap_round_trips_with_scalar_and_tuple_keys() {
    let mut m: HashMap<String, i64> = HashMap::new();
    m.insert("x".into(), 1);
    m.insert("y".into(), 2);
    let t = m.clone().to_term();
    assert_eq!(HashMap::<String, i64>::decode(TermRef::new(&t)), Ok(m));

    // Non-atom (tuple) keys are DATA, decoded via Decode -- the
    // Phoenix.Tracker `{node, key}` shape.
    let mut tk: HashMap<(i64, i64), String> = HashMap::new();
    tk.insert((1, 2), "a".into());
    tk.insert((3, 4), "b".into());
    let t = tk.clone().to_term();
    assert_eq!(
        HashMap::<(i64, i64), String>::decode(TermRef::new(&t)),
        Ok(tk)
    );
}

#[test]
fn btreemap_round_trips() {
    let mut m: BTreeMap<i64, String> = BTreeMap::new();
    m.insert(3, "three".into());
    m.insert(1, "one".into());
    let t = m.clone().to_term();
    assert_eq!(BTreeMap::<i64, String>::decode(TermRef::new(&t)), Ok(m));
}

#[test]
fn map_decode_of_a_non_map_is_wrong_type() {
    let integer = 42i64.to_term();
    assert_eq!(
        HashMap::<i64, i64>::decode(TermRef::new(&integer)),
        Err(ConvError::wrong_type("map", TermRef::new(&integer)))
    );
}

// --- bignums ----------------------------------------------------------------

#[test]
fn bignum_boundary_matrix_round_trips() {
    // i128 / u128 across the i64 boundary and to the extremes.
    for v in [0i128, 1, -1, i128::from(i64::MAX) + 1, i128::MAX, i128::MIN] {
        let t = v.to_term();
        assert_eq!(i128::decode(TermRef::new(&t)), Ok(v), "i128 {v}");
    }
    for v in [
        0u128,
        u128::from(u64::MAX),
        u128::from(u64::MAX) + 1,
        u128::MAX,
    ] {
        let t = v.to_term();
        assert_eq!(u128::decode(TermRef::new(&t)), Ok(v), "u128 {v}");
    }

    // BigInt: a value well beyond u128.
    let huge: BigInt = BigInt::from(u128::MAX) * BigInt::from(1_000_000i64);
    let t = huge.clone().to_term();
    assert_eq!(BigInt::decode(TermRef::new(&t)), Ok(huge));

    // A bignum decodes to the fixed-width target when it fits, IntRange when not.
    let over = (u128::from(u64::MAX) + 1).to_term();
    assert_eq!(
        u64::decode(TermRef::new(&over)),
        Err(ConvError::int_range("u64"))
    );
}

#[test]
fn bignum_encode_demotes_to_smallint_when_it_fits() {
    // `i128` / `BigInt` of a small value produces the SAME canonical term as a
    // smallint (the `Term::bigint` demote), so it decodes back as i64.
    let t = 5i128.to_term();
    assert_eq!(i64::decode(TermRef::new(&t)), Ok(5));
    let t = BigInt::from(5).to_term();
    assert_eq!(i64::decode(TermRef::new(&t)), Ok(5));
}

// --- iodata (decode-only) ---------------------------------------------------

#[test]
fn iodata_flattens_binary_charlist_and_nested_iolist() {
    // A bare binary.
    let t = Term::binary(b"abc".to_vec());
    assert_eq!(
        IoData::decode(TermRef::new(&t)).map(IoData::into_vec),
        Ok(b"abc".to_vec())
    );

    // A charlist `[104, 105]` = "hi".
    let t = cons_list(vec![104i64.to_term(), 105i64.to_term()], Term::nil());
    assert_eq!(
        IoData::decode(TermRef::new(&t)).map(IoData::into_vec),
        Ok(b"hi".to_vec())
    );

    // Nested: `[<<"a">>, [<<"b">>, 99], <<"d">>]` = "abcd" (99 = 'c').
    let inner = cons_list(
        vec![Term::binary(b"b".to_vec()), 99i64.to_term()],
        Term::nil(),
    );
    let t = cons_list(
        vec![
            Term::binary(b"a".to_vec()),
            inner,
            Term::binary(b"d".to_vec()),
        ],
        Term::nil(),
    );
    assert_eq!(
        IoData::decode(TermRef::new(&t)).map(IoData::into_vec),
        Ok(b"abcd".to_vec())
    );

    // A permitted binary TAIL: `[<<"x">> | <<"y">>]` = "xy".
    let t = Term::cons(Term::binary(b"x".to_vec()), Term::binary(b"y".to_vec()));
    assert_eq!(
        IoData::decode(TermRef::new(&t)).map(IoData::into_vec),
        Ok(b"xy".to_vec())
    );
}

#[test]
fn iodata_borrows_like_bytes_and_moves_into_an_encodable_binary() {
    let term = Term::binary(b"flattened".to_vec());
    let iodata = IoData::decode(TermRef::new(&term)).expect("binary is iodata");
    assert_eq!(iodata.as_ref(), b"flattened");
    assert_eq!(&*iodata, b"flattened");

    let allocation = iodata.as_ptr();
    let bytes = iodata.into_bytes();
    assert_eq!(bytes.as_ptr(), allocation, "the flattened buffer is moved");
    assert_eq!(bytes.to_term().as_binary(), Some(b"flattened".as_slice()));
}

#[test]
fn byte_wrapper_maps_accept_borrowed_slice_keys() {
    let key = b"dream".to_vec();
    let iodata =
        IoData::decode(TermRef::new(&Term::binary(key.clone()))).expect("binary is iodata");
    let binaries = HashMap::from([(Bytes::from(key.clone()), 1)]);
    let byte_lists = HashMap::from([(ByteList::from(key), 2)]);
    let iodata = HashMap::from([(iodata, 3)]);

    assert_eq!(binaries.get(b"dream".as_slice()), Some(&1));
    assert_eq!(byte_lists.get(b"dream".as_slice()), Some(&2));
    assert_eq!(iodata.get(b"dream".as_slice()), Some(&3));
}

#[test]
fn iodata_rejects_bad_bytes_and_improper_tails() {
    // An integer element outside 0..=255.
    let t = cons_list(vec![256i64.to_term()], Term::nil());
    let bad_byte = 256i64.to_term();
    assert_eq!(
        IoData::decode(TermRef::new(&t)),
        Err(ConvError::wrong_type(
            "iodata byte, binary, or nested list",
            TermRef::new(&bad_byte)
        ))
    );
    // A negative byte.
    let t = cons_list(vec![(-1i64).to_term()], Term::nil());
    let bad_byte = (-1i64).to_term();
    assert_eq!(
        IoData::decode(TermRef::new(&t)),
        Err(ConvError::wrong_type(
            "iodata byte, binary, or nested list",
            TermRef::new(&bad_byte)
        ))
    );
    // A non-binary improper tail `[1 | 2]`.
    let t = Term::cons(1i64.to_term(), 2i64.to_term());
    let tail = 2i64.to_term();
    assert_eq!(
        IoData::decode(TermRef::new(&t)),
        Err(ConvError::wrong_type(
            "iodata list tail or binary",
            TermRef::new(&tail)
        ))
    );
    // A wholly wrong shape (an atom).
    let t = Term::atom(erly_symbols::Atom::known("nope"));
    assert_eq!(
        IoData::decode(TermRef::new(&t)),
        Err(ConvError::wrong_type("iodata", TermRef::new(&t)))
    );
}

/// A 10M-element flat list and a deeply-nested iolist must both decode without
/// blowing the native stack (the traversal is iterative / heap-stacked).
#[test]
fn large_and_deeply_nested_inputs_do_not_overflow_the_stack() {
    // A long flat list decoded as Vec<i64>.
    let big: Vec<i64> = (0..1_000_000).collect();
    let t = big.clone().to_term();
    assert_eq!(
        Vec::<i64>::decode(TermRef::new(&t)).map(|v| v.len()),
        Ok(big.len())
    );

    // A deeply LEFT-nested iolist `[[[...[<<"z">>]...]]]` (10k deep).
    let mut nested = cons_list(vec![Term::binary(b"z".to_vec())], Term::nil());
    for _ in 0..10_000 {
        nested = cons_list(vec![nested], Term::nil());
    }
    assert_eq!(
        IoData::decode(TermRef::new(&nested)).map(IoData::into_vec),
        Ok(b"z".to_vec())
    );
}
