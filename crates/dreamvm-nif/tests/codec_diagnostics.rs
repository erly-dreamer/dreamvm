//! Codec diagnostic surfaces: error sources, failure display fallbacks,
//! wide-integer wrong-type labels, and word-kind classification.

#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use std::error::Error as _;
use std::sync::Arc;

use dreamvm_core_heap::region::RegionOwner;
use dreamvm_core_word::AtomTable;
use dreamvm_nif::ResourceError;
use dreamvm_nif::core_codec::{
    BeamEncode, CoreDecodeError, DecodeFailure, HeapMutSink, OwnedTerm, TermSink, TurnByteScratch,
    TurnDecoder,
};
use erly_symbols::{Atom, Ref};

#[test]
fn resource_decode_error_exposes_its_source() {
    let err = CoreDecodeError::Resource(ResourceError::AlreadyClosed);
    let source = err.source().expect("Resource variant retains its source");
    assert!(
        source.downcast_ref::<ResourceError>().is_some(),
        "the source must be the retained ResourceError"
    );
}

#[test]
fn decode_failure_display_falls_back_to_the_stored_classification() {
    // Decoders always fill `observed`, so an empty one only arises on a
    // directly constructed failure; the display must then use the stored
    // wrong-type classification instead of a generic placeholder.
    let failure = DecodeFailure {
        raw_term: OwnedTerm::from_i64(1),
        path: String::new(),
        observed: String::new(),
        error: CoreDecodeError::WrongType {
            expected: "map",
            actual: "tuple",
        },
    };
    assert_eq!(failure.to_string(), "expected map, got tuple");
}

#[test]
fn wide_integer_wrong_type_names_the_target_width() {
    let atoms = AtomTable::with_bootstrap();
    let mut region = RegionOwner::with_capacity(64, 4);
    let atom = region
        .with_heap_mut(|hm| {
            let mut sink = HeapMutSink::new(hm, &atoms);
            sink.intern_atom_str("nope")
        })
        .unwrap()
        .0
        .expect("intern probe atom");
    region
        .with_turn_read(atom, |read, bw| {
            let scratch = TurnByteScratch::new();
            let dec = TurnDecoder::new(read, &atoms, &scratch);
            assert_eq!(
                dec.decode::<i128>(bw).unwrap_err(),
                CoreDecodeError::WrongType {
                    expected: "i128",
                    actual: "atom",
                }
            );
            assert_eq!(
                dec.decode::<u128>(bw).unwrap_err(),
                CoreDecodeError::WrongType {
                    expected: "u128",
                    actual: "atom",
                }
            );
        })
        .unwrap();
}

#[test]
fn word_kind_diagnoses_boxed_identities() {
    let atoms = Arc::new(AtomTable::with_bootstrap());
    let mut region = RegionOwner::with_capacity(256, 16);
    let (reference, map, fun) = region
        .with_heap_mut(|hm| {
            let mut sink = HeapMutSink::new(hm, &atoms);
            let reference = Ref::new(Atom::known("nonode@nohost"), 0, &[1, 2, 3])
                .expect("ref")
                .encode_beam(&mut sink)?;
            let map = sink.write_map_pairs(&[])?;
            let fun = sink.write_export_fun(1, 2, 3)?;
            Ok::<_, dreamvm_nif::CoreEncodeError>((reference, map, fun))
        })
        .unwrap()
        .0
        .expect("build word-kind probes");
    region
        .with_turn_read(reference, |read, bw| {
            let scratch = TurnByteScratch::new();
            let dec = TurnDecoder::new(read, &atoms, &scratch);
            assert_eq!(
                dec.decode::<String>(bw).unwrap_err(),
                CoreDecodeError::WrongType {
                    expected: "UTF-8 binary",
                    actual: "reference",
                }
            );
        })
        .unwrap();
    region
        .with_turn_read(map, |read, bw| {
            let scratch = TurnByteScratch::new();
            let dec = TurnDecoder::new(read, &atoms, &scratch);
            assert_eq!(
                dec.decode::<u64>(bw).unwrap_err(),
                CoreDecodeError::WrongType {
                    expected: "u64",
                    actual: "map",
                }
            );
        })
        .unwrap();
    region
        .with_turn_read(fun, |read, bw| {
            let scratch = TurnByteScratch::new();
            let dec = TurnDecoder::new(read, &atoms, &scratch);
            assert_eq!(
                dec.decode::<BTreeMap<Atom, u8>>(bw).unwrap_err(),
                CoreDecodeError::WrongType {
                    expected: "map",
                    actual: "fun",
                }
            );
        })
        .unwrap();
}
