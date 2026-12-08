#![forbid(unsafe_code)]

//! `BifEnv`: a `#[bif]` decodes its arguments into owned Rust types through
//! `env.decode`, with the same shapes `encode_to_bif_ctx` writes.

#![cfg(feature = "derive")]

use std::collections::{BTreeMap, HashMap};

use dreamvm_core_bif::registry::{CoreBifEnv, fallback_ets_registry};
use dreamvm_core_bif::{BIF_RAW, BifVal, RegionOwnerBifExt};
use dreamvm_core_heap::region::RegionOwner;
use dreamvm_core_word::{AtomTable, RawWord, TAG_OVERFLOW};
use dreamvm_nif::BifEnv;
use dreamvm_nif::{
    Atom, BeamDecode, BeamEncode, CoreDecodeError, OwnedTerm, Pid, Ref, Resource,
    encode_to_bif_ctx, resource,
};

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
            let mut core =
                CoreBifEnv::with_defaults(ctx, RawWord::nil(), &atoms, fallback_ets_registry());
            let env = BifEnv::from_core(&mut core);
            (
                env.decode::<Nested>(nested_val),
                env.decode::<Reading>(reading_val),
                env.decode::<(i64, i64)>(nested_val),
                env.decode::<(
                    String,
                    (i64, (u8, Vec<(String, i64)>)),
                    BTreeMap<String, i64>,
                )>(BifVal::from_raw_unchecked_call(BIF_RAW, RawWord::small(5))),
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

#[derive(Debug, Clone, PartialEq, BeamEncode, BeamDecode)]
struct Account {
    name: String,
    balance: i64,
}

#[resource]
struct Counter(u64);

/// Terms a call has just built can sit in the overflow area, when the heap was full, and
/// every decoder reads them there.
#[test]
fn terms_that_spilled_in_this_call_decode_in_place() {
    fn check<T>(env: &mut BifEnv<'_, '_>, value: T)
    where
        T: BeamEncode + for<'a> BeamDecode<'a> + PartialEq + std::fmt::Debug,
    {
        let val = env.encode(&value).unwrap();
        assert_eq!(val.raw(BIF_RAW).tag(), TAG_OVERFLOW);
        assert_eq!(env.decode::<T>(val).unwrap(), value);

        // A copy that outlives the call reads the same.
        let owned = env.decode::<OwnedTerm>(val).unwrap();
        let copy = env.encode(&owned).unwrap();
        assert_eq!(env.decode::<T>(copy).unwrap(), value);
        // And so does a conversion through the external term type.
        let etf = env.decode::<erly_etf::Term>(val).unwrap();
        let copy = env.encode(&etf).unwrap();
        assert_eq!(env.decode::<T>(copy).unwrap(), value);
    }

    let atoms = AtomTable::with_bootstrap();
    let mut region = RegionOwner::with_capacity(1, 0);
    region
        .with_bif_ctx(|ctx| {
            let mut core =
                CoreBifEnv::with_defaults(ctx, RawWord::nil(), &atoms, fallback_ets_registry());
            let env = &mut BifEnv::from_core(&mut core);
            let account = Account {
                name: "a".repeat(100),
                balance: 1 << 62,
            };
            check(env, account.clone());
            check(env, vec![account.clone(), account.clone()]);
            check(env, (1.5f64, "short".to_owned(), u128::MAX));
            let many = |n: i64| (0..n).map(|i| (i, vec![i])).collect::<HashMap<_, _>>();
            check(env, many(3));
            check(env, many(500));
            let node = Atom::known("other@host");
            check(env, Pid::new(node.clone(), 7, 1, 3));
            check(env, Ref::new(node, 3, &[1, 2, 3]).unwrap());

            let counter = env.encode(&Resource::new(Counter(9))).unwrap();
            assert_eq!(counter.raw(BIF_RAW).tag(), TAG_OVERFLOW);
            assert_eq!(
                env.with_resource::<Counter, _>(counter, |state| state.0),
                Some(9)
            );
            let owned = env.decode::<Resource<Counter>>(counter).unwrap();
            assert_eq!(owned.with_value(|state| state.0), Ok(9));
            assert_eq!(
                owned.with_value(|_| env.with_resource::<Counter, _>(counter, |state| state.0)),
                Ok(None)
            );

            // The error names what it found, not the space it found it in.
            let map = env.encode(&account).unwrap();
            let wrong = env.decode::<(i64, i64)>(map).unwrap_err();
            assert!(wrong.to_string().ends_with("got map"), "{wrong}");
        })
        .unwrap();
}
