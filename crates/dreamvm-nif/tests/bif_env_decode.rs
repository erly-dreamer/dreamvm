#![forbid(unsafe_code)]

//! `BifEnvDecode`: a `#[bif]` decodes its arguments into owned Rust types through
//! `env.decode`, with the same shapes `encode_to_bif_ctx` writes.

#![cfg(feature = "derive")]

use std::collections::BTreeMap;

use dreamvm_core_bif::registry::{CoreBifEnv, fallback_ets_registry};
use dreamvm_core_bif::{BifVal, RegionOwnerBifExt};
use dreamvm_core_heap::region::RegionOwner;
use dreamvm_core_word::{AtomTable, RawWord};
use dreamvm_nif::core_codec::BifEnvDecode;
use dreamvm_nif::{BeamDecode, BeamEncode, CoreDecodeError, encode_to_bif_ctx};

#[derive(Debug, PartialEq, Eq, BeamEncode, BeamDecode)]
#[term(tuple)]
struct Reading {
    sensor: String,
    sample: (i64, Option<i64>),
}

type Nested = (
    String,
    (i64, (u8, Vec<(String, i64)>)),
    BTreeMap<String, i64>,
);

#[test]
fn nested_tuples_and_derived_structs_decode_from_a_bif_argument() {
    let atoms = AtomTable::with_bootstrap();
    let mut region = RegionOwner::with_capacity(4096, 256);
    let nested: Nested = (
        "outer".to_owned(),
        (-7, (255, vec![("a".to_owned(), 1), ("b".to_owned(), 2)])),
        BTreeMap::from([("k".to_owned(), 9)]),
    );
    let reading = Reading {
        sensor: "t1".to_owned(),
        sample: (12, Some(-3)),
    };

    let ((decoded_nested, decoded_reading, wrong_shape, wrong_range), _) = region
        .with_bif_ctx(|ctx| {
            let nested_val = encode_to_bif_ctx(&nested, ctx, &atoms).expect("encode nested tuple");
            let reading_val = encode_to_bif_ctx(&reading, ctx, &atoms).expect("encode struct");
            let env =
                CoreBifEnv::with_defaults(ctx, RawWord::nil(), &atoms, fallback_ets_registry());
            (
                env.decode::<Nested>(nested_val),
                env.decode::<Reading>(reading_val),
                env.decode::<(i64, i64)>(nested_val),
                env.decode::<(
                    String,
                    (i64, (u8, Vec<(String, i64)>)),
                    BTreeMap<String, i64>,
                )>(BifVal::from_raw_unchecked_call(RawWord::small(5))),
            )
        })
        .expect("bif ctx");

    assert_eq!(decoded_nested.expect("nested tuple decodes"), nested);
    assert_eq!(decoded_reading.expect("derived struct decodes"), reading);
    assert!(
        matches!(wrong_shape, Err(CoreDecodeError::WrongType { .. })),
        "{wrong_shape:?}"
    );
    assert!(
        matches!(wrong_range, Err(CoreDecodeError::WrongType { .. })),
        "{wrong_range:?}"
    );
}
