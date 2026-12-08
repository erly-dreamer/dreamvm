//! `Json<T>`: any serde type as a BEAM binary of JSON text.
#![forbid(unsafe_code)]
#![allow(missing_docs)]
#![cfg(feature = "serde")]

use std::collections::BTreeMap;

use dreamvm_core_bif::{BIF_RAW, BifErr, BifVal, CoreBifEnv, RegionOwnerBifExt, TermView};
use dreamvm_core_heap::binary::{alloc_binary_raw, alloc_sub_bin_raw};
use dreamvm_core_heap::ets::EtsRegistry;
use dreamvm_core_heap::{IsolateMemoryQuota, IsolateQuotaAccount, RegionOwner, with_isolate_quota};
use dreamvm_core_word::{AtomTable, RawWord};
use dreamvm_nif::typed_bif::{TypedBifEncodeReturn, TypedBifOut};
use dreamvm_nif::{BifEnv, Bytes, DecodeError, EncodeError, Json};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct Profile {
    name: String,
    score: f64,
    id: u64,
    tags: Vec<String>,
}

fn with_env<R>(young: usize, f: impl for<'call> FnOnce(&mut CoreBifEnv<'_, 'call, '_>) -> R) -> R {
    let atoms = AtomTable::with_bootstrap();
    let ets = EtsRegistry::new();
    let mut owner = RegionOwner::with_capacity(young, 0);
    owner
        .with_bif_ctx(|ctx| {
            f(&mut CoreBifEnv::with_defaults(
                ctx,
                RawWord::pid(1, 0),
                &atoms,
                &ets,
            ))
        })
        .unwrap()
        .0
}

#[test]
fn values_round_trip_as_json_text_on_and_off_the_heap() {
    for (tags, young) in [(0, 64), (40, 64), (0, 1), (40, 1)] {
        let profile = Profile {
            name: "Zoë".to_owned(),
            score: 0.1,
            id: u64::MAX,
            tags: vec!["tag".to_owned(); tags],
        };
        with_env(young, |env| {
            let val = BifEnv::from_core(env)
                .encode(&Json(profile.clone()))
                .unwrap();
            let TermView::Bytes(text) = env.view(val) else {
                panic!("binary");
            };
            assert_eq!(text.as_slice(), serde_json::to_vec(&profile).unwrap());
            assert_eq!(
                BifEnv::from_core(env)
                    .decode::<Json<Profile>>(val)
                    .unwrap()
                    .0,
                profile
            );
        });
    }
}

#[test]
fn failures_name_their_cause() {
    with_env(64, |env| {
        let atom = BifEnv::from_core(env).encode(&true).unwrap();
        assert!(matches!(
            BifEnv::from_core(env).decode::<Json<bool>>(atom),
            Err(DecodeError::WrongType { .. })
        ));
        for text in ["", "{", "[1] 2", "\"text\""] {
            let val = BifEnv::from_core(env)
                .encode(&Bytes::from(text.as_bytes()))
                .unwrap();
            assert_eq!(
                BifEnv::from_core(env).decode::<Json<u8>>(val),
                Err(DecodeError::InvalidJson)
            );
        }
        let keyed_by_list = BTreeMap::from([(vec![1], 1)]);
        assert_eq!(
            BifEnv::from_core(env).encode(&Json(keyed_by_list)),
            Err(EncodeError::JsonEncode)
        );
    });
}

#[test]
fn the_wrapper_behaves_like_its_value() {
    let mut list: Json<Vec<u8>> = Json::default();
    list.push(1);
    assert_eq!(list, Json::from(vec![1]));
    assert_eq!(list.len(), 1);
}

/// A binary match can leave JSON text starting in the middle of a byte.
#[test]
fn json_decodes_from_a_binary_that_starts_mid_byte() {
    for (items, young) in [(1, 256), (20, 256), (200, 256), (1, 1), (200, 1)] {
        let want: Vec<u32> = (1000..1000 + items).collect();
        let text = serde_json::to_vec(&want).unwrap();
        let mut carry = 0xA0;
        let mut shifted = Vec::new();
        for byte in &text {
            shifted.push(carry | (byte >> 4));
            carry = byte << 4;
        }
        shifted.push(carry);
        with_env(young, |env| {
            let heap = &mut env.ctx.heap;
            let whole = alloc_binary_raw(heap, &shifted);
            let part = alloc_sub_bin_raw(heap, 0, 4, whole, 0, text.len()).unwrap();
            let part = BifVal::from_raw_unchecked_call(BIF_RAW, part);
            assert_eq!(
                BifEnv::from_core(env).decode::<Json<Vec<u32>>>(part),
                Ok(Json(want))
            );
        });
    }
}

#[test]
fn text_over_the_memory_quota_is_a_system_limit() {
    let unlimited = IsolateMemoryQuota::unlimited;
    let quotas = [
        IsolateMemoryQuota {
            max_binary_bytes: 1024,
            ..unlimited()
        },
        IsolateMemoryQuota {
            max_total_bytes: 1024,
            ..unlimited()
        },
    ];
    let text = || Json("x".repeat(64 * 1024));
    for quota in quotas {
        let account = IsolateQuotaAccount::new(quota);
        with_env(64, |env| {
            with_isolate_quota(Some(&account), || {
                assert_eq!(
                    BifEnv::from_core(env).encode(&text()),
                    Err(EncodeError::SystemLimit)
                );
                let returned = TypedBifOut::new(text()).lower_typed_bif_ret(env);
                assert_eq!(returned.into_result(), Err(BifErr::SystemLimit));
            });
        });
        assert!(account.total_live_bytes() <= 1024);
    }
}
