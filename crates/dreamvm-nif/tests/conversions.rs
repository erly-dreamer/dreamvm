//! Scalar-matrix + derive round-trips for `dreamvm-nif`.
//!
//! Encode/decode agreement is checked against terms this crate builds; the
//! `.beam`-level dogfood (round-trip through a real VM) lives in
//! `dreamvm-test/tests/nif_convert.rs`.

use dreamvm_nif::{ConvError, Decode, DecodeRef, Encode, EncodeExt, TermRef};
use dreamvm_term::Term;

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
        Err(ConvError::IntRange { target: "i32" })
    );
    let negative = (-1i64).to_term();
    assert_eq!(
        u8::decode(TermRef::new(&negative)),
        Err(ConvError::IntRange { target: "u8" })
    );
}

#[test]
fn non_integer_decoded_as_integer_is_wrong_type() {
    assert_eq!(
        i64::decode(TermRef::new(&2.5f64.to_term())),
        Err(ConvError::WrongType {
            expected: "integer"
        })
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
        Err(ConvError::WrongType {
            expected: "boolean"
        })
    );
}

#[test]
fn atom_round_trips_by_content() {
    let a = erly_symbols::Atom::known("hello_world");
    let t = a.clone().to_term();
    assert_eq!(erly_symbols::Atom::decode(TermRef::new(&t)), Ok(a));
}

#[test]
fn borrowing_set_round_trips() {
    let bin = b"hello".to_vec().to_term();
    assert_eq!(
        <&[u8]>::decode_ref(TermRef::new(&bin)),
        Ok(b"hello".as_slice())
    );
    assert_eq!(<&str>::decode_ref(TermRef::new(&bin)), Ok("hello"));

    // Owned counterparts.
    assert_eq!(Vec::<u8>::decode(TermRef::new(&bin)), Ok(b"hello".to_vec()));
    assert_eq!(String::decode(TermRef::new(&bin)), Ok("hello".to_string()));
}

#[test]
fn str_decode_rejects_invalid_utf8() {
    let bin = [0xffu8, 0xfe].to_vec().to_term();
    assert_eq!(<&str>::decode_ref(TermRef::new(&bin)), Err(ConvError::Utf8));
}

#[test]
fn term_error_folds_to_badarg() {
    let _exc: dreamvm_error::Exception = ConvError::UnknownVariant.into();
}

// --- derives ---------------------------------------------------------------

#[derive(Debug, PartialEq, Decode, Encode)]
struct Point {
    x: i64,
    y: i64,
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

#[test]
fn struct_map_default_round_trips() {
    let p = Point { x: 3, y: -4 };
    let t = Point { x: 3, y: -4 }.to_term();
    assert!(t.is_map(), "struct defaults to a map");
    assert_eq!(Point::decode(TermRef::new(&t)), Ok(p));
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
        Err(ConvError::MissingKey { key: "y" })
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
fn enum_unknown_tag_is_unknown_variant() {
    let bogus = Term::atom(erly_symbols::Atom::known("nope"));
    assert_eq!(
        Msg::decode(TermRef::new(&bogus)),
        Err(ConvError::UnknownVariant)
    );
    let bogus_tuple = Term::tuple(vec![
        Term::atom(erly_symbols::Atom::known("nope")),
        1i64.to_term(),
    ]);
    assert_eq!(
        Msg::decode(TermRef::new(&bogus_tuple)),
        Err(ConvError::UnknownVariant)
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
        Err(ConvError::MissingKey { key: "label" })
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
        (atom_key("blob"), vec![1u8, 2, 3].to_term()),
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
    assert_eq!(
        Inbound::decode(TermRef::new(&b"garbage".to_vec().to_term())),
        Err(ConvError::UnknownVariant)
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
