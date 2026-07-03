//! Scalar-matrix + derive round-trips for `dreamvm-nif`.
//!
//! Encode/decode agreement is checked against terms this crate builds; the
//! `.beam`-level dogfood (round-trip through a real VM) lives in
//! `dreamvm-test/tests/nif_convert.rs`.

use dreamvm_nif::{FromTerm, IntoTerm, TermError};
use dreamvm_term::Term;

fn roundtrip_int<T>(v: T)
where
    T: IntoTerm + Copy + std::fmt::Debug + PartialEq + for<'a> FromTerm<'a>,
{
    let t = v.into_term();
    assert_eq!(T::from_term(&t), Ok(v), "int round-trip for {v:?}");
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
    let big = u64::MAX.into_term();
    assert_eq!(
        i32::from_term(&big),
        Err(TermError::IntRange { target: "i32" })
    );
    let negative = (-1i64).into_term();
    assert_eq!(
        u8::from_term(&negative),
        Err(TermError::IntRange { target: "u8" })
    );
}

#[test]
fn non_integer_decoded_as_integer_is_wrong_type() {
    assert_eq!(
        i64::from_term(&2.5f64.into_term()),
        Err(TermError::WrongType {
            expected: "integer"
        })
    );
}

#[test]
fn bool_atom_and_float_round_trip() {
    assert_eq!(bool::from_term(&true.into_term()), Ok(true));
    assert_eq!(bool::from_term(&false.into_term()), Ok(false));
    assert_eq!(f64::from_term(&2.5f64.into_term()), Ok(2.5));
    assert_eq!(f32::from_term(&1.5f32.into_term()), Ok(1.5f32));

    // Unknown atom is not a boolean; the string compare simply misses -- no
    // atom-table growth.
    let other = Term::atom(erly_symbols::Atom::known("maybe"));
    assert_eq!(
        bool::from_term(&other),
        Err(TermError::WrongType {
            expected: "boolean"
        })
    );
}

#[test]
fn atom_round_trips_by_content() {
    let a = erly_symbols::Atom::known("hello_world");
    let t = a.clone().into_term();
    assert_eq!(erly_symbols::Atom::from_term(&t), Ok(a));
}

#[test]
fn borrowing_set_round_trips() {
    let bin = b"hello".as_slice().into_term();
    assert_eq!(<&[u8]>::from_term(&bin), Ok(b"hello".as_slice()));
    assert_eq!(<&str>::from_term(&bin), Ok("hello"));

    // Owned counterparts.
    assert_eq!(Vec::<u8>::from_term(&bin), Ok(b"hello".to_vec()));
    assert_eq!(String::from_term(&bin), Ok("hello".to_string()));
}

#[test]
fn str_decode_rejects_invalid_utf8() {
    let bin = [0xff, 0xfe].as_slice().into_term();
    assert_eq!(<&str>::from_term(&bin), Err(TermError::Utf8));
}

#[test]
fn term_error_folds_to_badarg() {
    let _exc: dreamvm_error::Exception = TermError::UnknownVariant.into();
}

// --- derives ---------------------------------------------------------------

#[derive(Debug, PartialEq, FromTerm, IntoTerm)]
struct Point {
    x: i64,
    y: i64,
}

#[derive(Debug, PartialEq, FromTerm, IntoTerm)]
#[term(tuple)]
struct Pair {
    a: u32,
    b: u32,
}

#[derive(Debug, PartialEq, FromTerm, IntoTerm)]
#[term(record = "rgb")]
struct Rgb {
    r: u8,
    g: u8,
    b: u8,
}

#[derive(Debug, PartialEq, FromTerm, IntoTerm)]
struct WithDefault {
    present: i64,
    #[term(default)]
    absent: i64,
    #[term(rename = "erl_key")]
    renamed: bool,
}

#[derive(Debug, PartialEq, FromTerm, IntoTerm)]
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
    let t = Point { x: 3, y: -4 }.into_term();
    assert!(t.is_map(), "struct defaults to a map");
    assert_eq!(Point::from_term(&t), Ok(p));
}

#[test]
fn struct_missing_key_is_missing_key_error() {
    // A map without `y`.
    let t = Term::map_from_pairs(vec![(
        Term::atom(erly_symbols::Atom::known("x")),
        1i64.into_term(),
    )]);
    assert_eq!(
        Point::from_term(&t),
        Err(TermError::MissingKey { key: "y" })
    );
}

#[test]
fn struct_tuple_and_record_round_trip() {
    let pair = Pair { a: 1, b: 2 };
    let t = Pair { a: 1, b: 2 }.into_term();
    assert_eq!(t.as_tuple().map(<[Term]>::len), Some(2));
    assert_eq!(Pair::from_term(&t), Ok(pair));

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
    .into_term();
    // {rgb, 10, 20, 30}
    let elems = t.as_tuple().expect("record is a tuple");
    assert_eq!(elems.len(), 4);
    assert_eq!(elems[0].as_atom().map(|a| a.atom().as_str()), Some("rgb"));
    assert_eq!(Rgb::from_term(&t), Ok(rgb));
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
    .into_term();
    assert_eq!(WithDefault::from_term(&t), Ok(full));

    // A map missing `absent` decodes it to Default (0); `renamed` reads the
    // `erl_key` atom.
    let partial = Term::map_from_pairs(vec![
        (
            Term::atom(erly_symbols::Atom::known("present")),
            7i64.into_term(),
        ),
        (
            Term::atom(erly_symbols::Atom::known("erl_key")),
            false.into_term(),
        ),
    ]);
    assert_eq!(
        WithDefault::from_term(&partial),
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
        assert_eq!(Msg::from_term(&encoded), Ok(msg));
    }
}

#[test]
fn enum_unit_variant_is_a_bare_atom_and_rename_applies() {
    assert_eq!(
        Msg::Ping.into_term().as_atom().map(|a| a.atom().as_str()),
        Some("ping")
    );
    assert_eq!(
        Msg::Goodbye
            .into_term()
            .as_atom()
            .map(|a| a.atom().as_str()),
        Some("bye")
    );
}

#[test]
fn enum_struct_variant_default_is_map_payload_tuple_override_is_positional() {
    // Data -> {data, #{len => .., ok => ..}}
    let d = Msg::Data { len: 5, ok: true }.into_term();
    let elems = d.as_tuple().expect("tuple");
    assert_eq!(elems[0].as_atom().map(|a| a.atom().as_str()), Some("data"));
    assert!(elems[1].is_map(), "default struct-variant payload is a map");

    // Raw (#[term(tuple)]) -> {raw, A, B}
    let r = Msg::Raw { a: 1, b: 2 }.into_term();
    let elems = r.as_tuple().expect("tuple");
    assert_eq!(elems.len(), 3);
    assert_eq!(elems[0].as_atom().map(|a| a.atom().as_str()), Some("raw"));
    assert_eq!(elems[1].as_int(), Some(1));
}

#[test]
fn enum_unknown_tag_is_unknown_variant() {
    let bogus = Term::atom(erly_symbols::Atom::known("nope"));
    assert_eq!(Msg::from_term(&bogus), Err(TermError::UnknownVariant));
    let bogus_tuple = Term::tuple(vec![
        Term::atom(erly_symbols::Atom::known("nope")),
        1i64.into_term(),
    ]);
    assert_eq!(Msg::from_term(&bogus_tuple), Err(TermError::UnknownVariant));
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
    .into_term()
}
