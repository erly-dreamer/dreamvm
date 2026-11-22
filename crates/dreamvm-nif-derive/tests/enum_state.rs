#![forbid(unsafe_code)]
//! Source enum variant and field names never share a namespace with generated
//! codec identifiers or control names.

use std::fmt::Debug;
use std::sync::Arc;

use dreamvm_core_word::AtomTable;
use dreamvm_nif::{Atom, Decode, Encode, TurnByteScratch, TurnDecoder, encode_to_detached_slab};

#[derive(Clone, Debug, PartialEq, Eq, Encode, Decode)]
enum Units {
    Start,
    Init,
    Done,
    TupleTag,
    Terminal,
    Variant0,
}

#[derive(Clone, Debug, PartialEq, Eq, Encode, Decode)]
enum Tuples<T> {
    Start(T),
    Init(T),
    Done(T),
    TupleTag(T),
    Terminal(T),
    Variant0(T),
}

#[derive(Clone, Debug, PartialEq, Eq, Encode, Decode)]
enum Named<T> {
    Start { value: T },
    Init { value: T },
    Done { value: T },
    TupleTag { value: T },
    Terminal { value: T },
    Variant0 { value: T },
}

#[derive(Clone, Debug, PartialEq, Eq, Encode, Decode)]
enum Positional {
    #[term(tuple)]
    Start { value: u64 },
    #[term(tuple)]
    Init { value: u64 },
    #[term(tuple)]
    Done { value: u64 },
    #[term(tuple)]
    TupleTag { value: u64 },
    #[term(tuple)]
    Terminal { value: u64 },
    #[term(tuple)]
    Variant0 { value: u64 },
}

#[derive(Clone, Debug, PartialEq, Eq, Encode, Decode)]
enum ShadowLocals {
    NamedMap {
        __sink: u64,
        __tag: u64,
        __pairs: u64,
        __map: Option<u64>,
    },
    #[term(tuple)]
    NamedTuple {
        __sink: u64,
        __tag: u64,
        __elems: u64,
    },
}

#[derive(Encode)]
struct MapPayload {
    value: u64,
}

fn decode_wire<T: for<'a> Decode<'a> + Debug + PartialEq>(source: impl Encode, expected: T) {
    let atoms = Arc::new(AtomTable::with_bootstrap());
    let slab =
        encode_to_detached_slab(&source, Arc::clone(&atoms), None).expect("wire fixture encodes");
    let scratch = TurnByteScratch::new();
    let decoded = slab
        .with_turn_read(&[], |read, root| {
            let dec = TurnDecoder::new(read, &atoms, &scratch);
            T::decode_beam(&dec, root)
        })
        .expect("wire fixture decodes");
    assert_eq!(decoded, expected);
}

fn roundtrip<T: Encode + for<'a> Decode<'a> + Clone + Debug + PartialEq>(value: T) {
    decode_wire(value.clone(), value);
}

#[test]
fn generated_controls_do_not_reserve_unit_tuple_map_or_positional_variant_names() {
    for (tag, expected) in [
        ("start", Units::Start),
        ("init", Units::Init),
        ("done", Units::Done),
        ("tuple_tag", Units::TupleTag),
        ("terminal", Units::Terminal),
        ("variant0", Units::Variant0),
    ] {
        decode_wire(Atom::known(tag), expected.clone());
        roundtrip(expected);
    }

    for (tag, expected) in [
        ("start", Tuples::Start(42_u64)),
        ("init", Tuples::Init(42)),
        ("done", Tuples::Done(42)),
        ("tuple_tag", Tuples::TupleTag(42)),
        ("terminal", Tuples::Terminal(42)),
        ("variant0", Tuples::Variant0(42)),
    ] {
        decode_wire((Atom::known(tag), 42_u64), expected.clone());
        roundtrip(expected);
    }

    for (tag, expected) in [
        ("start", Named::Start { value: 42_u64 }),
        ("init", Named::Init { value: 42 }),
        ("done", Named::Done { value: 42 }),
        ("tuple_tag", Named::TupleTag { value: 42 }),
        ("terminal", Named::Terminal { value: 42 }),
        ("variant0", Named::Variant0 { value: 42 }),
    ] {
        decode_wire(
            (Atom::known(tag), MapPayload { value: 42 }),
            expected.clone(),
        );
        roundtrip(expected);
    }

    for (tag, expected) in [
        ("start", Positional::Start { value: 42 }),
        ("init", Positional::Init { value: 42 }),
        ("done", Positional::Done { value: 42 }),
        ("tuple_tag", Positional::TupleTag { value: 42 }),
        ("terminal", Positional::Terminal { value: 42 }),
        ("variant0", Positional::Variant0 { value: 42 }),
    ] {
        decode_wire((Atom::known(tag), 42_u64), expected.clone());
        roundtrip(expected);
    }

    roundtrip(ShadowLocals::NamedMap {
        __sink: 1,
        __tag: 2,
        __pairs: 3,
        __map: Some(4),
    });
    roundtrip(ShadowLocals::NamedTuple {
        __sink: 10,
        __tag: 20,
        __elems: 30,
    });
}
